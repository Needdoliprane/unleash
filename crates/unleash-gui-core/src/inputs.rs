// SPDX-License-Identifier: Apache-2.0
//! Entrées typées, validation de charge utile et métadonnées d'import de secrets (`ADR-03`, `ADR-27`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ts_rs::TS;
use unleash_domain::{CommandId, ProjectId, Sha256Digest};
use unleash_protocol::{MAX_CLIENT_UPLOAD_BYTES, OperationName};
use uuid::Uuid;

use crate::errors::PresentationError;

/// Taille maximale autorisée pour une charge utile JSON reçue de la `WebView` (1 MiB).
pub const MAX_GUI_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Profondeur JSON maximale inspectée pour le rejet récursif d'`actor_ref` dans les payloads.
const MAX_PAYLOAD_INSPECTION_DEPTH: usize = 32;

/// Requête typée envoyée par la `WebView` vers une opération de lecture (`OperationKind::Query`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiQueryInput {
    /// Identifiant optionnel du projet ciblé.
    #[ts(type = "string | null")]
    pub project_id: Option<ProjectId>,
    /// Paramètres JSON stricts (taille bornée, `actor_ref` interdit).
    #[ts(type = "Record<string, unknown>")]
    pub payload: Map<String, Value>,
}

/// Commande typée envoyée par la `WebView` vers une opération mutante (`OperationKind::Command`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiCommandInput {
    /// Identifiant optionnel du projet ciblé.
    #[ts(type = "string | null")]
    pub project_id: Option<ProjectId>,
    /// Identifiant UUID de l'agrégat ciblé.
    #[ts(type = "string")]
    pub aggregate_id: Uuid,
    /// Révision attendue par contrôle de concurrence optimiste.
    #[ts(type = "number")]
    pub expected_revision: u64,
    /// Clé d'idempotence durable conservée sur retry/reconnexion.
    #[ts(type = "string")]
    pub command_id: CommandId,
    /// Charge utile métier JSON (`actor_ref` interdit).
    #[ts(type = "Record<string, unknown>")]
    pub payload: Map<String, Value>,
}

/// Paramètres d'abonnement au flux d'événements via un `tauri::ipc::Channel` borné.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiSubscribeInput {
    /// Projet optionnel à filtrer.
    #[ts(type = "string | null")]
    pub project_id: Option<ProjectId>,
    /// Agrégat optionnel à filtrer.
    #[ts(type = "string | null")]
    pub aggregate_id: Option<Uuid>,
    /// Nombre maximal d'événements par lot (`1..=200`).
    pub batch_limit: Option<u32>,
}

/// Paramètres de rendu Markdown vers AST sûr côté Rust.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiMarkdownInput {
    /// Contenu Markdown brut non fiable à convertir en AST borné.
    pub markdown: String,
}

/// Métadonnées non secrètes extraites d'une commande `BeginSecretImport` afin de lier la session
/// côté hôte à son `secret_ref_id` et son `purpose` attendu (`REQ-SEC-003`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeginSecretImportMeta {
    /// Identifiant de session (`aggregate_id` de la commande `BeginSecretImport`).
    pub session_id: String,
    /// Référence logique cible (`target_id` si renseigné, sinon `session_id`).
    pub target_ref: String,
    /// Intention métier `purpose` si présente et non vide dans la charge utile.
    pub purpose: Option<String>,
}

/// Valide les bornes de taille et l'absence de tentative d'usurpation `actor_ref` dans le payload
/// (y compris dans les objets et tableaux imbriqués, jusqu'à une profondeur bornée).
///
/// # Errors
/// Retourne [`PresentationError::InvalidInput`] si le payload dépasse [`MAX_GUI_PAYLOAD_BYTES`],
/// dépasse la profondeur d'inspection autorisée ou contient `actor_ref`.
pub fn validate_webview_payload(payload: &Map<String, Value>) -> Result<(), PresentationError> {
    reject_nested_actor_ref_map(payload, 0)?;
    let serialized = serde_json::to_vec(payload).map_err(|e| PresentationError::InvalidInput {
        detail: format!("Payload JSON invalide : {e}"),
    })?;
    if serialized.len() > MAX_GUI_PAYLOAD_BYTES {
        return Err(PresentationError::InvalidInput {
            detail: format!(
                "Payload WebView trop volumineux ({} octets > plafond {})",
                serialized.len(),
                MAX_GUI_PAYLOAD_BYTES
            ),
        });
    }
    Ok(())
}

fn reject_nested_actor_ref_map(
    map: &Map<String, Value>,
    depth: usize,
) -> Result<(), PresentationError> {
    if depth > MAX_PAYLOAD_INSPECTION_DEPTH {
        return Err(PresentationError::InvalidInput {
            detail: format!(
                "Profondeur JSON du payload supérieure au plafond ({MAX_PAYLOAD_INSPECTION_DEPTH})"
            ),
        });
    }
    for (key, value) in map {
        if matches!(key.as_str(), "actor_ref" | "delegated_actor") {
            return Err(PresentationError::InvalidInput {
                detail: format!("Le champ {key} est interdit depuis la WebView"),
            });
        }
        reject_nested_actor_ref_value(value, depth + 1)?;
    }
    Ok(())
}

fn reject_nested_actor_ref_value(value: &Value, depth: usize) -> Result<(), PresentationError> {
    if depth > MAX_PAYLOAD_INSPECTION_DEPTH {
        return Err(PresentationError::InvalidInput {
            detail: format!(
                "Profondeur JSON du payload supérieure au plafond ({MAX_PAYLOAD_INSPECTION_DEPTH})"
            ),
        });
    }
    match value {
        Value::Object(obj) => reject_nested_actor_ref_map(obj, depth),
        Value::Array(items) => {
            for item in items {
                reject_nested_actor_ref_value(item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Payload JSON préparé et éventuels octets bruts d'un téléversement en ligne (`UX-CSV-001`).
pub type PreparedCommandPayload = (Map<String, Value>, Option<Vec<u8>>);

/// Prépare et valide le payload d'une commande mutante, en traduisant notamment
/// `source.kind = "client_upload_inline"` pour `ImportAutomationData` en source `client_upload`
/// avec digest SHA-256 et octets bruts à téléverser via `ClientUploadSegment` (`UX-CSV-001`).
///
/// # Errors
/// Retourne [`PresentationError::InvalidInput`] si `actor_ref` est présent, si le format
/// `client_upload_inline` est invalide ou si la taille dépasse les plafonds.
pub fn prepare_command_payload(
    verified: OperationName,
    payload: &Map<String, Value>,
) -> Result<PreparedCommandPayload, PresentationError> {
    reject_nested_actor_ref_map(payload, 0)?;

    let mut effective_payload = payload.clone();
    let inline_bytes = if let Some(source_val) = payload.get("source")
        && let Some(source_obj) = source_val.as_object()
        && source_obj.get("kind").and_then(Value::as_str) == Some("client_upload_inline")
    {
        if verified != OperationName::ImportAutomationData {
            return Err(PresentationError::InvalidInput {
                detail: String::from(
                    "source.kind='client_upload_inline' n'est autorisé que pour ImportAutomationData",
                ),
            });
        }
        if !source_obj.keys().all(|k| k == "kind" || k == "csv_utf8") {
            return Err(PresentationError::InvalidInput {
                detail: String::from(
                    "source client_upload_inline n'accepte que les champs 'kind' et 'csv_utf8'",
                ),
            });
        }
        let csv_utf8 = source_obj
            .get("csv_utf8")
            .and_then(Value::as_str)
            .ok_or_else(|| PresentationError::InvalidInput {
                detail: String::from(
                    "source.csv_utf8 requis sous forme de chaîne UTF-8 pour client_upload_inline",
                ),
            })?;
        let bytes = csv_utf8.as_bytes().to_vec();
        let byte_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if byte_len > MAX_CLIENT_UPLOAD_BYTES {
            return Err(PresentationError::InvalidInput {
                detail: format!(
                    "Données CSV inline trop volumineuses ({byte_len} octets > {MAX_CLIENT_UPLOAD_BYTES})"
                ),
            });
        }
        let digest = Sha256Digest::from_bytes(&bytes);
        effective_payload.insert(
            String::from("source"),
            serde_json::json!({
                "kind": "client_upload",
                "byte_length": byte_len,
                "sha256": digest,
            }),
        );
        Some(bytes)
    } else {
        None
    };

    validate_webview_payload(&effective_payload)?;
    Ok((effective_payload, inline_bytes))
}

/// Extrait les métadonnées non secrètes d'une commande `BeginSecretImport` (`None` pour toute autre opération).
#[must_use]
pub fn extract_begin_secret_import_meta(
    verified: OperationName,
    effective_payload: &Map<String, Value>,
    aggregate_id: Uuid,
) -> Option<BeginSecretImportMeta> {
    if verified != OperationName::BeginSecretImport {
        return None;
    }
    let session_id = aggregate_id.to_string();
    let purpose = effective_payload
        .get("purpose")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let target_ref = effective_payload
        .get("target_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| session_id.clone(), str::to_owned);
    Some(BeginSecretImportMeta {
        session_id,
        target_ref,
        purpose,
    })
}
