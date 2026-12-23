// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, decode_query_payload, internal_ipc_error, invalid_projection,
    query_projection_response,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::worker_launch::parse_raw_test_observation_doc;
use crate::worker_launch::parse_state_str;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use unleash_domain::EvidenceId;
use unleash_domain::ProjectId;
use unleash_domain::Sha256Digest;
use unleash_protocol::IpcError;
use unleash_protocol::MAX_FRAME_BYTES;
use unleash_protocol::QueryEnvelope;
use unleash_protocol::QueryResponse;
use unleash_protocol::ReasonCode;
use unleash_protocol::dto::CompareReportsQuery;
use unleash_protocol::dto::CompareReportsResponse;
use unleash_protocol::dto::GetIntegrationQuery;
use unleash_protocol::dto::GetReportSnapshotQuery;
use unleash_protocol::dto::KnowledgeEntryItem;
use unleash_protocol::dto::KnowledgeEntryProvenance;
use unleash_protocol::dto::ListReportsQuery as WireListReportsQuery;
use unleash_protocol::dto::ListReportsResponse;
use unleash_protocol::dto::ReadEvidenceQuery as WireReadEvidenceQuery;
use unleash_protocol::dto::ReadEvidenceResponse;
use unleash_protocol::dto::ReportDiffEntry;
use unleash_protocol::dto::ReportSummaryItem;
use unleash_protocol::dto::SearchKnowledgeQuery as WireSearchKnowledgeQuery;
use unleash_protocol::dto::SearchKnowledgeResponse;
use unleash_protocol::encode_base64_standard;
use unleash_protocol::parse_json_value_strict;
use unleash_store::StoreError;
use unleash_store::UnleashStore;
use unleash_store::knowledge_index::KnowledgeCoverageStatus;
use unleash_store::knowledge_index::KnowledgeEntityKind;
use unleash_store::knowledge_index::KnowledgeFreshnessStatus;
use unleash_store::knowledge_index::RequiredFreshness;
use unleash_store::knowledge_index::SearchKnowledgeQuery as StoreSearchKnowledgeQuery;
use unleash_store::reports::ReadEvidenceQuery as StoreReadEvidenceQuery;
use unleash_store::reports::ReportFormat as StoreReportFormat;
use unleash_store::reports::summarize_report_costs_value;
use uuid::Uuid;

use super::integration_publish::read_get_integration_conn;
use super::primitives::{
    ensure_query_project_scope, paginate_slice, parse_pagination, read_snapshot_projection,
    read_verified_cas_bytes_conn,
};
use super::reports_exports::{
    enforce_evidence_project_scope_sql, evaluate_report_completeness, map_knowledge_entity_kinds,
    map_report_record_to_wire, parse_db_project_id, parse_store_report_format_str,
    read_report_snapshot_row_conn, store_to_wire_report_format, wire_to_store_report_format,
};
use super::studio_helpers::enforce_target_project_visibility;
use super::{DEFAULT_EVIDENCE_MAX_BYTES, DEFAULT_PAGE_SIZE, MAX_EVIDENCE_MAX_BYTES};

// ============================================================================
// Queries Connaissance, Intégration, Rapports & Preuves
// ============================================================================

pub(super) async fn query_read_evidence(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireReadEvidenceQuery = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let max_bytes = input
        .max_bytes
        .unwrap_or(DEFAULT_EVIDENCE_MAX_BYTES)
        .min(MAX_EVIDENCE_MAX_BYTES);
    if max_bytes == 0 {
        return Err(invalid_projection());
    }
    let offset = input.offset.unwrap_or(0);
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            enforce_evidence_project_scope_sql(
                conn,
                input.evidence_id,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        let page = store.read_evidence(StoreReadEvidenceQuery {
            evidence_id: Some(input.evidence_id.as_uuid()),
            run_id: None,
            action_id: None,
            kind: None,
            availability: None,
            limit: Some(1),
            offset: Some(0),
        })?;
        let view = page
            .value
            .observations
            .into_iter()
            .chain(page.value.claims)
            .chain(page.value.judgments)
            .next()
            .ok_or_else(|| StoreError::NotFound(String::from("Preuve introuvable")))?;

        let media_fallback = view
            .media_type
            .unwrap_or_else(|| String::from("application/octet-stream"));
        let byte_fallback = view.byte_length.unwrap_or(0);
        let (total_bytes, media_type, content, has_more) = read_evidence_slice_content(
            &store,
            &view.availability,
            view.object_state.as_deref(),
            view.object_hash,
            &media_fallback,
            byte_fallback,
            offset,
            max_bytes,
        )?;

        let summary = format!(
            "{}:{} (producer={})",
            view.kind.as_str(),
            view.snapshot_ref.as_deref().unwrap_or("none"),
            view.producer_id
        );
        let summary = enrich_evidence_read_summary(
            &store,
            &view.availability,
            view.object_state.as_deref(),
            view.object_hash,
            view.kind.as_str(),
            summary,
        );
        let resp = ReadEvidenceResponse {
            evidence_id: EvidenceId::from_uuid(view.evidence_id),
            kind: view.kind.as_str().to_owned(),
            action_id: view.action_id,
            run_id: view.run_id,
            snapshot_ref: view.snapshot_ref,
            object_hash: view.object_hash,
            producer_id: view.producer_id,
            observed_at_ms: view.observed_at_ms.as_i64(),
            availability: view.availability,
            summary,
            media_type,
            total_bytes,
            offset,
            content,
            has_more,
        };
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: resp,
            cursor: page.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de preuve interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Extraction bornée d'un objet CAS de preuve avec propagation stricte de corruption"
)]
fn read_evidence_slice_content(
    store: &UnleashStore,
    availability: &str,
    object_state: Option<&str>,
    object_hash: Sha256Digest,
    media_fallback: &str,
    byte_fallback: u64,
    offset: u64,
    max_bytes: u32,
) -> Result<(u64, String, Option<String>, bool), StoreError> {
    if availability != "available" || object_state != Some("live") {
        return Ok((byte_fallback, media_fallback.to_owned(), None, false));
    }
    let artifacts_dir = store.config().artifacts_dir.clone();
    let bytes = store
        .read_snapshot(|conn, _| read_verified_cas_bytes_conn(conn, &artifacts_dir, object_hash))?;
    let total = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let start = usize::try_from(offset)
        .unwrap_or(bytes.len())
        .min(bytes.len());
    let max_len = usize::try_from(max_bytes).unwrap_or(DEFAULT_EVIDENCE_MAX_BYTES as usize);
    let end = start.saturating_add(max_len).min(bytes.len());
    let slice = bytes.get(start..end).unwrap_or(&[]);
    let text = if media_fallback
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/octet-stream"))
    {
        unleash_protocol::encode_base64_standard(slice)
    } else {
        String::from_utf8_lossy(slice).into_owned()
    };
    let more = end < bytes.len();
    Ok((total, media_fallback.to_owned(), Some(text), more))
}

fn enrich_evidence_read_summary(
    store: &UnleashStore,
    availability: &str,
    object_state: Option<&str>,
    object_hash: Sha256Digest,
    kind: &str,
    base: String,
) -> String {
    if kind != "observation" || availability != "available" || object_state != Some("live") {
        return base;
    }
    let artifacts_dir = store.config().artifacts_dir.clone();
    let Ok(bytes) = store
        .read_snapshot(|conn, _| read_verified_cas_bytes_conn(conn, &artifacts_dir, object_hash))
    else {
        return base;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return base;
    };
    let Ok(doc) = parse_json_value_strict(text) else {
        return base;
    };
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.raw-test-observation.v1") => {
            if let Ok((_obs, _meta, parsed)) = parse_raw_test_observation_doc(&doc) {
                let state = parse_state_str(parsed.parse_state);
                if let Some(counts) = parsed.counts {
                    return format!(
                        "{base}; parse_state={state}; cases={}/{}/{}/{}",
                        counts.total, counts.passed, counts.failed, counts.skipped
                    );
                }
                return format!("{base}; parse_state={state}");
            }
            base
        }
        Some("unleash.test-execution-observation.v1") => {
            if let Some(st) = doc.pointer("/result/parse_state").and_then(Value::as_str) {
                return format!("{base}; parse_state={st}");
            }
            base
        }
        _ => base,
    }
}

const MAX_EXPORT_READ_BLOCK_BYTES: usize = 1_048_576;
const MAX_EXPORT_WIRE_INT: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadExportArtifactPayload {
    artifact_ref: Value,
    offset_bytes: u64,
    limit_bytes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportArtifactRefObject {
    kind: String,
    export_id: String,
    digest: String,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    schema_version: Option<String>,
}

struct ParsedExportArtifactRef {
    export_id: Uuid,
    digest: Sha256Digest,
    size_bytes: Option<u64>,
}

fn parse_export_artifact_ref(val: &Value) -> Result<ParsedExportArtifactRef, IpcError> {
    let invalid = || invalid_projection();
    match val {
        Value::String(raw) => {
            let rest = raw.strip_prefix("export:").ok_or_else(invalid)?;
            let (id_part, hash_part) = rest.split_once(':').ok_or_else(invalid)?;
            let export_id = Uuid::parse_str(id_part)
                .ok()
                .filter(|id| !id.is_nil() && id.to_string() == id_part)
                .ok_or_else(invalid)?;
            let digest: Sha256Digest = hash_part.parse().map_err(|_| invalid())?;
            Ok(ParsedExportArtifactRef {
                export_id,
                digest,
                size_bytes: None,
            })
        }
        Value::Object(_) => {
            let obj: ExportArtifactRefObject =
                serde_json::from_value(val.clone()).map_err(|_| invalid())?;
            if obj.kind != "artifact_export" {
                return Err(invalid());
            }
            if let Some(ref mt) = obj.media_type
                && mt != "application/json"
            {
                return Err(invalid());
            }
            if let Some(ref sv) = obj.schema_version
                && sv != "1"
                && sv != "unleash.export.v1"
            {
                return Err(invalid());
            }
            if let Some(sz) = obj.size_bytes
                && !(1..=MAX_EXPORT_WIRE_INT).contains(&sz)
            {
                return Err(invalid());
            }
            let export_id = Uuid::parse_str(&obj.export_id)
                .ok()
                .filter(|id| !id.is_nil() && id.to_string() == obj.export_id)
                .ok_or_else(invalid)?;
            let digest: Sha256Digest = obj.digest.parse().map_err(|_| invalid())?;
            Ok(ParsedExportArtifactRef {
                export_id,
                digest,
                size_bytes: obj.size_bytes,
            })
        }
        _ => Err(invalid()),
    }
}

pub(super) async fn dispatch_read_artifact(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    match query.payload.get("artifact_ref") {
        Some(Value::String(s)) if s.starts_with("export:") => {
            query_read_export_artifact(state, session, query).await
        }
        Some(Value::Object(map))
            if map.get("kind").and_then(Value::as_str) == Some("artifact_export") =>
        {
            query_read_export_artifact(state, session, query).await
        }
        _ => {
            crate::discovery_receipt_service::read(Arc::clone(&state.store), session, query.clone())
                .await
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Lecture CAS autorisée par projet d'un export Report/Bundle avec bornage trame et vérification empreinte"
)]
async fn query_read_export_artifact(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: ReadExportArtifactPayload = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let parsed = parse_export_artifact_ref(&payload.artifact_ref)?;
    if !(1..=MAX_EXPORT_READ_BLOCK_BYTES).contains(&payload.limit_bytes)
        || payload.offset_bytes > MAX_EXPORT_WIRE_INT
    {
        return Err(invalid_projection());
    }
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let artifacts_dir = store.config().artifacts_dir.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let export_id_str = parsed.export_id.to_string();
            let row: Option<(Option<String>, String)> = conn
                .query_row(
                    "SELECT project_id, payload_json
                       FROM events
                      WHERE aggregate_type = 'artifact_export'
                        AND aggregate_id = ?1
                        AND event_type IN ('ReportExported', 'BundleExported')
                      ORDER BY sequence DESC
                      LIMIT 1",
                    [&export_id_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((proj_raw, ev_payload_raw)) = row else {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            };
            let export_project = proj_raw
                .as_deref()
                .map(|s| parse_db_project_id(s, "events.project_id"))
                .transpose()?;
            enforce_target_project_visibility(
                export_project,
                explicit_project,
                allowed.as_ref(),
                "Artefact d'export introuvable",
            )?;

            let ev_doc: Value = serde_json::from_str(&ev_payload_raw).map_err(|e| {
                StoreError::StorageCorrupt(format!("events.payload_json export corrompu : {e}"))
            })?;
            let recorded_hash = ev_doc
                .get("artifact_hash")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    StoreError::StorageCorrupt(String::from(
                        "artifact_hash absent sur événement export",
                    ))
                })?;
            if recorded_hash != parsed.digest.as_prefixed_str() {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            }

            let obj_meta: Option<(i64, String)> = conn
                .query_row(
                    "SELECT o.byte_length, o.media_type
                       FROM object_references r
                       JOIN object_records o ON o.object_hash = r.object_hash
                      WHERE r.owner_kind = 'artifact_export'
                        AND r.owner_id = ?1
                        AND r.object_hash = ?2
                        AND r.state = 'live'
                        AND o.state = 'live'
                      LIMIT 1",
                    params![export_id_str, parsed.digest.as_prefixed_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((byte_len_i64, media_type)) = obj_meta else {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            };
            let total_bytes = u64::try_from(byte_len_i64).map_err(|_| {
                StoreError::StorageCorrupt(String::from("object_records.byte_length négative"))
            })?;
            if let Some(expected_sz) = parsed.size_bytes
                && expected_sz != total_bytes
            {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            }

            let bytes = read_verified_cas_bytes_conn(conn, &artifacts_dir, parsed.digest)?;
            let actual_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            if actual_bytes != total_bytes || payload.offset_bytes > actual_bytes {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("Plage d'octets hors limites de l'artefact d'export"),
                });
            }
            let start =
                usize::try_from(payload.offset_bytes).map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("offset_bytes invalide"),
                })?;
            let end = start.saturating_add(payload.limit_bytes).min(bytes.len());
            let chunk = bytes.get(start..end).unwrap_or(&[]);
            let next_offset_bytes =
                (end < bytes.len()).then(|| u64::try_from(end).unwrap_or(u64::MAX));

            Ok(json!({
                "project_id": export_project,
                "artifact_ref": {
                    "kind": "artifact_export",
                    "export_id": export_id_str,
                    "digest": parsed.digest.as_prefixed_str(),
                    "size_bytes": actual_bytes,
                    "media_type": media_type,
                },
                "offset_bytes": payload.offset_bytes,
                "data_base64": encode_base64_standard(chunk),
                "next_offset_bytes": next_offset_bytes,
            }))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture d'artefact d'export interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let resp = QueryResponse {
        request_id: query.request_id,
        watermark: Some(snapshot.cursor),
        result: snapshot.value,
    };
    let encoded_len = serde_json::to_vec(&resp)
        .map_err(|_| internal_ipc_error("Sérialisation lecture export impossible", None))?
        .len();
    if encoded_len > MAX_FRAME_BYTES {
        return Err(IpcError::from_reason(
            ReasonCode::LocalResourceExhausted,
            "Le bloc d'artefact d'export dépasse la limite de trame",
        ));
    }
    Ok(resp)
}

fn knowledge_entry_has_individual_proof(
    it: &unleash_store::knowledge_index::KnowledgeSearchItem,
) -> bool {
    it.digest.is_some()
        && it.observed_at_ms.is_some()
        && it.method.is_some()
        && matches!(
            it.consistency.as_deref(),
            Some(
                "git_tree_coherent"
                    | "atomic_fs_coherent"
                    | "immutable_version_coherent"
                    | "recorded"
            )
        )
}

pub(super) async fn query_search_knowledge(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireSearchKnowledgeQuery = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let Some(project_id) = query.project_id else {
        return Err(invalid_projection());
    };
    let (limit, _) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let entity_kinds = map_knowledge_entity_kinds(input.kinds.as_deref())?;
    let required_freshness = match input.freshness.as_deref() {
        Some("fresh") => RequiredFreshness::Current,
        Some("stale" | "any") | None => RequiredFreshness::CurrentOrExplicitlyPartial,
        Some(_) => return Err(invalid_projection()),
    };

    let limit_u32 = u32::try_from(limit).unwrap_or(DEFAULT_PAGE_SIZE);
    let store = Arc::clone(&state.store);
    let result = tokio::task::spawn_blocking(move || {
        store.search_knowledge(StoreSearchKnowledgeQuery {
            project_id,
            query: input.query.unwrap_or_default(),
            entity_kinds,
            required_freshness,
            limit: Some(limit_u32),
            opaque_cursor: input.opaque_cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche de connaissances interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let freshness_label = match result.freshness.status {
        KnowledgeFreshnessStatus::Current => "fresh",
        KnowledgeFreshnessStatus::Stale => "stale",
        KnowledgeFreshnessStatus::Unavailable => "unavailable",
    };
    let item_freshness_label = match result.freshness.status {
        KnowledgeFreshnessStatus::Current => "fresh",
        KnowledgeFreshnessStatus::Stale => "stale",
        KnowledgeFreshnessStatus::Unavailable => "unknown",
    };
    let coverage_label = match result.coverage_status {
        KnowledgeCoverageStatus::Complete => "complete",
        KnowledgeCoverageStatus::Partial => "partial",
        KnowledgeCoverageStatus::Stale => "stale",
        KnowledgeCoverageStatus::Unavailable => "unavailable",
    };
    let items = result
        .items
        .into_iter()
        .map(|it| {
            let has_proof = knowledge_entry_has_individual_proof(&it);
            let confidence = if has_proof {
                match result.freshness.status {
                    KnowledgeFreshnessStatus::Current => "verified",
                    KnowledgeFreshnessStatus::Stale => "inferred",
                    KnowledgeFreshnessStatus::Unavailable => "unverified",
                }
            } else {
                "unverified"
            };
            let provenance = KnowledgeEntryProvenance {
                source_kind: it.provenance_kind,
                source_ref: it.reference.clone(),
                digest: it.digest,
                observed_at_ms: it.observed_at_ms.map(|ts| ts.as_i64()),
                consistency: it.consistency,
                method: it.method,
                access_scope: Some(it.access_scope),
            };
            KnowledgeEntryItem {
                entry_id: it.entity_id,
                kind: match it.entity_kind {
                    KnowledgeEntityKind::SourceSnapshot => String::from("snapshot"),
                    KnowledgeEntityKind::Workspace => String::from("artifact"),
                    KnowledgeEntityKind::DiscoveryReceipt => String::from("document"),
                    KnowledgeEntityKind::RegistryEntry => String::from("symbol"),
                },
                title: it.reference,
                freshness: String::from(item_freshness_label),
                confidence: String::from(confidence),
                provenance_ref: it.provenance_ref,
                provenance: Some(provenance),
            }
        })
        .collect();

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: SearchKnowledgeResponse {
                items,
                index_generation_id: result.freshness.active_generation_id,
                coverage_status: Some(String::from(coverage_label)),
                freshness_status: Some(String::from(freshness_label)),
                limitations: result.limitations,
                next_cursor: result.opaque_next_cursor,
            },
            cursor: result.watermark,
        },
    )
}

pub(super) async fn query_get_integration(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetIntegrationQuery = decode_query_payload(query)?;
    if input.integration_id.is_none() && input.candidate_id.is_none() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            read_get_integration_conn(conn, &input, explicit_project, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture d'intégration interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn load_visible_report_snapshot(
    store: &UnleashStore,
    report_id: Uuid,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<
    unleash_store::SnapshotProjection<unleash_store::reports::ReportSnapshotDetail>,
    StoreError,
> {
    store.read_snapshot(|conn, _| {
        let row = read_report_snapshot_row_conn(conn, report_id)?;
        enforce_target_project_visibility(
            row.project_id,
            explicit_project,
            allowed,
            "Rapport scellé introuvable",
        )
    })?;
    store
        .get_report_snapshot(report_id)
        .map_err(|err| match err {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::HistoryUnavailable),
                ..
            } => StoreError::NotFound(String::from("Rapport scellé introuvable")),
            other => other,
        })
}

pub(super) async fn query_get_report_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetReportSnapshotQuery = decode_query_payload(query)?;
    let report_id = Uuid::parse_str(input.report_id.trim()).map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let artifacts_dir = store.config().artifacts_dir.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail =
            load_visible_report_snapshot(&store, report_id, explicit_project, allowed.as_ref())?;
        let content_value = if detail.value.report.format == StoreReportFormat::Json {
            let live_on_disk = store.read_snapshot(|conn, _| {
                let obj_state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM object_records WHERE object_hash = ?1",
                        [detail.value.report.content_hash.as_prefixed_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                if obj_state.as_deref() == Some("live") {
                    let bytes = read_verified_cas_bytes_conn(
                        conn,
                        &artifacts_dir,
                        detail.value.report.content_hash,
                    )?;
                    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                        StoreError::StorageCorrupt(format!(
                            "contenu JSON de rapport corrompu : {e}"
                        ))
                    })?;
                    Ok(Some(val))
                } else {
                    Ok(None)
                }
            })?;
            match (live_on_disk, detail.value.content_utf8.as_deref()) {
                (Some(val), _) => Some(val),
                (None, Some(s)) => {
                    let val: Value = serde_json::from_str(s).map_err(|e| {
                        StoreError::StorageCorrupt(format!(
                            "contenu JSON de rapport corrompu : {e}"
                        ))
                    })?;
                    Some(val)
                }
                (None, None) => None,
            }
        } else {
            None
        };
        let proj = map_report_record_to_wire(
            &detail.value.report,
            content_value.as_ref(),
            detail.value.content_utf8.as_deref(),
            &detail.value.missing_sources,
            detail.value.content_available,
        );
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: proj,
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du rapport scellé interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

#[expect(
    clippy::too_many_lines,
    reason = "Projection ListReports avec vérification complétude des sections et synthèse de coûts non nulle"
)]
pub(super) async fn query_list_reports(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireListReportsQuery = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store_format = input
        .format
        .map(wire_to_store_report_format)
        .transpose()
        .map_err(|e| store_error_to_ipc_error(&e, None))?;
    let store = Arc::clone(&state.store);
    let artifacts_dir = store.config().artifacts_dir.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let proj_str = explicit_project.map(|id| id.to_string());
            let fmt_str = store_format.map(|f| f.as_str().to_owned());
            let mut stmt = conn.prepare(
                "SELECT report_id, project_id, subject_kind, subject_id, format,
                        sections_json, missing_sources_json, content_hash, created_at_ms
                   FROM report_snapshots
                  WHERE (?1 IS NULL OR project_id = ?1)
                    AND (?2 IS NULL OR subject_kind = ?2)
                    AND (?3 IS NULL OR subject_id = ?3)
                    AND (?4 IS NULL OR format = ?4)
                  ORDER BY created_at_ms DESC, report_id ASC",
            )?;
            let rows = stmt
                .query_map(
                    params![proj_str, input.subject_kind, input.subject_id, fmt_str],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, i64>(8)?,
                        ))
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;

            let mut filtered = Vec::new();
            for (
                rep_id,
                pid_raw,
                subject_kind,
                subject_id,
                fmt_raw,
                sections_json,
                missing_json,
                hash_raw,
                created_ms,
            ) in rows
            {
                let pid = pid_raw
                    .as_deref()
                    .map(|s| {
                        s.parse::<ProjectId>().map_err(|_| {
                            StoreError::StorageCorrupt(String::from(
                                "report_snapshots.project_id invalide",
                            ))
                        })
                    })
                    .transpose()?;
                let visible = match (pid, explicit_project, allowed.as_ref()) {
                    (Some(p), Some(ep), _) if p != ep => false,
                    (Some(p), _, Some(set)) => set.contains(&p),
                    (None, Some(_), _) | (None, _, Some(_)) => false,
                    _ => true,
                };
                if !visible {
                    continue;
                }
                let fmt = parse_store_report_format_str(&fmt_raw)?;
                let requested_sections: Vec<String> = serde_json::from_str(&sections_json)
                    .map_err(|e| {
                        StoreError::StorageCorrupt(format!("sections_json corrompu : {e}"))
                    })?;
                let missing: Vec<Value> = serde_json::from_str(&missing_json).map_err(|e| {
                    StoreError::StorageCorrupt(format!("missing_sources_json corrompu : {e}"))
                })?;
                let digest: Sha256Digest = hash_raw.parse().map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "report_snapshots.content_hash invalide",
                    ))
                })?;
                let obj_state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM object_records WHERE object_hash = ?1",
                        [digest.as_prefixed_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let content_available = obj_state.as_deref() == Some("live");
                let (content_value, content_utf8) = if content_available {
                    match read_verified_cas_bytes_conn(conn, &artifacts_dir, digest) {
                        Ok(bytes) if fmt == StoreReportFormat::Json => {
                            let val = serde_json::from_slice::<Value>(&bytes).ok();
                            (val, None)
                        }
                        Ok(bytes) => (None, String::from_utf8(bytes).ok()),
                        Err(_) => (None, None),
                    }
                } else {
                    (None, None)
                };
                let is_complete = evaluate_report_completeness(
                    fmt,
                    &requested_sections,
                    missing.is_empty(),
                    content_available,
                    content_value.as_ref(),
                    content_utf8.as_deref(),
                );
                let verdict = content_value
                    .as_ref()
                    .and_then(|v| v.pointer("/sections/outcome/latest_verdict"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let cost_summary = content_value
                    .as_ref()
                    .and_then(|v| v.pointer("/sections/costs"))
                    .and_then(summarize_report_costs_value);

                filtered.push(ReportSummaryItem {
                    report_id: rep_id,
                    title: format!("{subject_kind} {subject_id}"),
                    scope: subject_kind,
                    status: String::from(if is_complete { "complete" } else { "partial" }),
                    verdict,
                    cost_summary,
                    format: store_to_wire_report_format(fmt),
                    revision: 1,
                    created_at_ms: created_ms,
                });
            }
            let (items, next_cursor) = paginate_slice(filtered, limit, offset);
            Ok(ListReportsResponse { items, next_cursor })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Liste des rapports interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

pub(super) async fn query_compare_reports(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: CompareReportsQuery = decode_query_payload(query)?;
    let left_id = Uuid::parse_str(input.left_report_id.trim()).map_err(|_| invalid_projection())?;
    let right_id =
        Uuid::parse_str(input.right_report_id.trim()).map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let left =
            load_visible_report_snapshot(&store, left_id, explicit_project, allowed.as_ref())?;
        let right =
            load_visible_report_snapshot(&store, right_id, explicit_project, allowed.as_ref())?;
        for detail in [&left.value, &right.value] {
            if detail.report.format == StoreReportFormat::Json
                && let Some(raw) = detail.content_utf8.as_deref()
            {
                let _: Value = serde_json::from_str(raw).map_err(|e| {
                    StoreError::StorageCorrupt(format!("contenu JSON de rapport corrompu : {e}"))
                })?;
            }
        }
        let cmp = store
            .compare_reports(left_id, right_id)
            .map_err(|err| match err {
                StoreError::ContractViolation {
                    reason: Some(ReasonCode::HistoryUnavailable),
                    ..
                } => StoreError::NotFound(String::from("Rapport scellé introuvable")),
                other => other,
            })?;
        let entries_all = cmp
            .value
            .section_diffs
            .into_iter()
            .map(|sd| ReportDiffEntry {
                key: sd.section.clone(),
                left_verdict: sd.left_digest.map(|d| d.as_prefixed_str()),
                right_verdict: sd.right_digest.map(|d| d.as_prefixed_str()),
                summary: format!("{} ({})", sd.section, sd.status),
            })
            .collect::<Vec<_>>();
        let (entries, next_cursor) = paginate_slice(entries_all, limit, offset);
        let missing_sections = cmp
            .value
            .missing_sources
            .into_iter()
            .map(|m| format!("{}:{} ({})", m.kind, m.reference, m.reason))
            .collect();
        let truncated = next_cursor.is_some();
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: CompareReportsResponse {
                left_report_id: input.left_report_id,
                right_report_id: input.right_report_id,
                entries,
                missing_sections,
                truncated,
                next_cursor,
            },
            cursor: cmp.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Comparaison de rapports interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}
