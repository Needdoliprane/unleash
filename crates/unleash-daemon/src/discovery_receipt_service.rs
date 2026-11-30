// SPDX-License-Identifier: Apache-2.0
//! Requêtes bornées du reçu de découverte et de son artefact conservé.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use unleash_domain::{ProjectId, Sha256Digest};
use unleash_protocol::{
    ErrorCode, IpcError, MAX_FRAME_BYTES, QueryEnvelope, QueryResponse, ReasonCode, RetryClass,
    encode_base64_standard, is_well_formed_cursor,
};
use unleash_store::{DiscoveryReceiptArtifact, UnleashStore};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;

const RECEIPT_KIND: &str = "discovery_receipt";
const SCHEMA_VERSION: &str = "unleash.discovery.v1";
const MEDIA_TYPE: &str = "application/json";
const MAX_WIRE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetReceipt {
    receipt_id: String,
    #[serde(default = "default_page_size")]
    page_size: u8,
    opaque_cursor: Option<String>,
}

const fn default_page_size() -> u8 {
    50
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArtifact {
    artifact_ref: ArtifactRef,
    offset_bytes: u64,
    limit_bytes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactRef {
    kind: String,
    receipt_id: String,
    schema_version: String,
    digest: String,
    size_bytes: u64,
    media_type: String,
}

impl ArtifactRef {
    fn parse(&self) -> Result<DiscoveryReceiptArtifact, IpcError> {
        if self.kind != RECEIPT_KIND
            || self.schema_version != SCHEMA_VERSION
            || self.media_type != MEDIA_TYPE
            || !(1..=MAX_WIRE_INTEGER).contains(&self.size_bytes)
        {
            return Err(invalid_query());
        }
        let receipt_id = Uuid::parse_str(&self.receipt_id)
            .ok()
            .filter(|id| !id.is_nil() && id.to_string() == self.receipt_id)
            .ok_or_else(invalid_query)?;
        let digest = Sha256Digest::parse_hex(
            self.digest
                .strip_prefix("sha256:")
                .ok_or_else(invalid_query)?,
        )
        .map_err(|_| invalid_query())?;
        Ok(DiscoveryReceiptArtifact {
            receipt_id,
            digest,
            size_bytes: self.size_bytes,
        })
    }
}

pub(crate) async fn get(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query_project(&query)?;
    let payload: GetReceipt =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_query())?;
    if payload.receipt_id.is_empty() || !(1..=100).contains(&payload.page_size) {
        return Err(invalid_query());
    }
    // Cette projection tient sur une seule page et n'émet aucun curseur : un curseur bien formé
    // désigne une collecte qui n'est plus servie (REQ-KNOW-005, interfaces.md). Le reçu est
    // autorisé avant ce diagnostic, pour ne rien révéler d'un reçu masqué.
    let unserved_collection = match payload.opaque_cursor.as_deref() {
        None => false,
        Some(cursor) if is_well_formed_cursor(cursor) => true,
        Some(_) => return Err(invalid_query()),
    };
    let actor = session.actor_id.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_discovery_receipt_snapshot(&actor, project, &payload.receipt_id)
    })
    .await
    .map_err(|_| interrupted_read())?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    if unserved_collection {
        return Err(IpcError::from_reason(
            ReasonCode::CursorExpired,
            "Collecte de l'historique du reçu non servie ; reprendre par une première page",
        ));
    }
    let watermark = Some(projection.cursor);
    if let Some(receipt) = projection.value.receipt {
        let response = QueryResponse {
            request_id: query.request_id,
            watermark,
            result: receipt_projection(project, "receipt", receipt),
        };
        if fits_frame(&response)? {
            return Ok(response);
        }
    }
    bounded_response(QueryResponse {
        request_id: query.request_id,
        watermark,
        result: receipt_projection(
            project,
            "receipt_artifact",
            artifact_value(projection.value.artifact),
        ),
    })
}

pub(crate) async fn read(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query_project(&query)?;
    let payload: ReadArtifact =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_query())?;
    let artifact = payload.artifact_ref.parse()?;
    let actor = session.actor_id.clone();
    let offset_bytes = payload.offset_bytes;
    let projection = tokio::task::spawn_blocking(move || {
        store.read_discovery_receipt_block_snapshot(
            &actor,
            project,
            artifact,
            offset_bytes,
            payload.limit_bytes,
        )
    })
    .await
    .map_err(|_| interrupted_read())?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    bounded_response(QueryResponse {
        request_id: query.request_id,
        watermark: Some(projection.cursor),
        result: json!({
            "project_id": project,
            "artifact_ref": artifact_value(artifact),
            "offset_bytes": offset_bytes,
            "data_base64": encode_base64_standard(&projection.value.bytes),
            "next_offset_bytes": projection.value.next_offset_bytes,
        }),
    })
}

fn query_project(query: &QueryEnvelope) -> Result<ProjectId, IpcError> {
    query
        .project_id
        .filter(|project| !project.as_uuid().is_nil())
        .ok_or_else(invalid_query)
}

fn artifact_value(artifact: DiscoveryReceiptArtifact) -> Value {
    json!({
        "kind": RECEIPT_KIND,
        "receipt_id": artifact.receipt_id,
        "schema_version": SCHEMA_VERSION,
        "digest": artifact.digest.as_prefixed_str(),
        "size_bytes": artifact.size_bytes,
        "media_type": MEDIA_TYPE,
    })
}

fn receipt_projection(project: ProjectId, field: &str, receipt: Value) -> Value {
    // La fraîcheur courante et la complétude de l'historique exigent une collecte dédiée.
    Value::Object(Map::from_iter([
        ("project_id".to_owned(), json!(project)),
        (field.to_owned(), receipt),
        ("current_freshness".to_owned(), json!("unknown")),
        ("use_state".to_owned(), json!("unused")),
        (
            "history".to_owned(),
            json!({
                "items": [],
                "coverage": {"status": "incomplete"},
                "next_cursor": null,
            }),
        ),
    ]))
}

fn fits_frame(response: &QueryResponse) -> Result<bool, IpcError> {
    serde_json::to_vec(response)
        .map(|bytes| bytes.len() <= MAX_FRAME_BYTES)
        .map_err(|_| interrupted_read())
}

fn bounded_response(response: QueryResponse) -> Result<QueryResponse, IpcError> {
    if fits_frame(&response)? {
        Ok(response)
    } else {
        Err(IpcError::from_reason(
            ReasonCode::LocalResourceExhausted,
            "La lecture du reçu dépasse la limite de trame",
        ))
    }
}

fn invalid_query() -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Paramètres de lecture du reçu invalides",
        RetryClass::Never,
    )
}

fn interrupted_read() -> IpcError {
    IpcError::new(
        ErrorCode::InternalFailure,
        None,
        "Lecture du reçu interrompue",
        RetryClass::Never,
    )
}
