// SPDX-License-Identifier: Apache-2.0
//! Vérification passive et bornée de `POST /api/show` sur un pair Ollama loopback déjà vérifié.
//! Aucun proxy implicite, aucune redirection suivie, aucune nouvelle tentative ; tout champ
//! `remote_host` ou `remote_model` déclare un offload cloud et échoue de manière fermée.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde_json::{Value, json};
use unleash_domain::Sha256Digest;
use unleash_protocol::parse_json_value_strict;

const MAX_SHOW_RESPONSE_BYTES: usize = 1_048_576;

/// Preuve locale de la vérification passive `POST /api/show`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaShowVerification {
    /// Route `/api/show` interrogée sur l'origine configurée.
    pub show_endpoint: String,
    /// Empreinte SHA-256 des octets JSON reçus dans la borne.
    pub response_digest: Sha256Digest,
}

/// Échec fermé de la vérification passive `/api/show`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OllamaShowError {
    /// Cible, modèle ou délai hors du contrat loopback local.
    #[error("invalid local show target")]
    InvalidTarget,
    /// Redirection HTTP 3xx détectée et refusée sans suivi.
    #[error("local show redirect refused")]
    RedirectRejected,
    /// Échec réseau, timeout ou statut HTTP différent de 200 OK.
    #[error("local show request failed")]
    RequestFailed,
    /// Réponse supérieure au plafond borné (1 MiB).
    #[error("local show response exceeded bound")]
    ResponseTooLarge,
    /// Réponse JSON invalide ou non structurée en objet.
    #[error("local show response invalid")]
    InvalidResponse,
    /// Le modèle déclare un relais cloud (`remote_host` ou `remote_model`).
    #[error("local show declared remote offload")]
    RemoteOffloadDeclared,
}

fn contains_remote_offload(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, val)| {
            ((key == "remote_host" || key == "remote_model") && !val.is_null())
                || contains_remote_offload(val)
        }),
        Value::Array(items) => items.iter().any(contains_remote_offload),
        _ => false,
    }
}

fn validate_show_url(
    endpoint: &str,
    resolved_addr: SocketAddr,
) -> Result<reqwest::Url, OllamaShowError> {
    if !resolved_addr.ip().is_loopback() || resolved_addr.port() == 0 {
        return Err(OllamaShowError::InvalidTarget);
    }
    let mut url = reqwest::Url::parse(endpoint).map_err(|_| OllamaShowError::InvalidTarget)?;
    let host = url
        .host_str()
        .ok_or(OllamaShowError::InvalidTarget)?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = url
        .port_or_known_default()
        .ok_or(OllamaShowError::InvalidTarget)?;
    let host_matches = if host == "localhost" {
        true
    } else {
        host.parse::<IpAddr>()
            .ok()
            .filter(IpAddr::is_loopback)
            .is_some_and(|ip| ip == resolved_addr.ip())
    };
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !host_matches
        || port != resolved_addr.port()
        || !matches!(url.path(), "/" | "/api/chat" | "/api/show")
    {
        return Err(OllamaShowError::InvalidTarget);
    }
    url.set_path("/api/show");
    Ok(url)
}

/// Exécute une seule requête passive `POST /api/show` (`{"name": model}`) vers `resolved_addr`,
/// sans proxy, sans redirection et dans `timeout`.
///
/// # Errors
/// Refuse toute cible non loopback, redirection `3xx`, statut non `200`, réponse > 1 MiB,
/// JSON non objet ou présence de `remote_host`/`remote_model`.
pub async fn verify_local_ollama_show(
    endpoint: &str,
    resolved_addr: SocketAddr,
    model: &str,
    timeout: Duration,
) -> Result<OllamaShowVerification, OllamaShowError> {
    if model.trim().is_empty() || model.len() > 256 || timeout.is_zero() {
        return Err(OllamaShowError::InvalidTarget);
    }
    let url = validate_show_url(endpoint, resolved_addr)?;
    let timeout = timeout.min(Duration::from_secs(60));
    let mut builder = reqwest::Client::builder()
        .tls_backend_rustls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(timeout.min(Duration::from_secs(2)))
        .timeout(timeout);
    if url.host_str() == Some("localhost") {
        builder = builder.resolve("localhost", resolved_addr);
    }
    let client = builder
        .build()
        .map_err(|_| OllamaShowError::RequestFailed)?;
    let req_body = serde_json::to_vec(&json!({ "name": model }))
        .map_err(|_| OllamaShowError::InvalidTarget)?;

    let body = tokio::time::timeout(timeout, async {
        let mut response = client
            .post(url.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(req_body)
            .send()
            .await
            .map_err(|_| OllamaShowError::RequestFailed)?;
        if response.status().is_redirection() {
            return Err(OllamaShowError::RedirectRejected);
        }
        if response.status() != reqwest::StatusCode::OK {
            return Err(OllamaShowError::RequestFailed);
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_SHOW_RESPONSE_BYTES as u64)
        {
            return Err(OllamaShowError::ResponseTooLarge);
        }
        let mut received = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| OllamaShowError::RequestFailed)?
        {
            if received.len().saturating_add(chunk.len()) > MAX_SHOW_RESPONSE_BYTES {
                return Err(OllamaShowError::ResponseTooLarge);
            }
            received.extend_from_slice(&chunk);
        }
        Ok(received)
    })
    .await
    .map_err(|_| OllamaShowError::RequestFailed)??;

    let text = std::str::from_utf8(&body).map_err(|_| OllamaShowError::InvalidResponse)?;
    let doc = parse_json_value_strict(text).map_err(|_| OllamaShowError::InvalidResponse)?;
    if !doc.is_object() {
        return Err(OllamaShowError::InvalidResponse);
    }
    if contains_remote_offload(&doc) {
        return Err(OllamaShowError::RemoteOffloadDeclared);
    }
    Ok(OllamaShowVerification {
        show_endpoint: url.to_string(),
        response_digest: Sha256Digest::from_bytes(&body),
    })
}
