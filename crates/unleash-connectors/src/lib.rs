// SPDX-License-Identifier: Apache-2.0
//! # unleash-connectors
//!
//! Responsabilité exclusive : Adaptateurs documentaires F013 (`Google Drive`, `OneDrive`, `Notion`),
//! flux `OAuth` 2.0 `PKCE` `S256` et boucle locale `RFC 8252`, garde politique fail-closed
//! avant réseau, téléchargement borné avec calcul d'empreinte `SHA-256` à la volée, et maintien
//! de l'invariant d'issue inconnue (`OutcomeUnknown`) sans retry automatique sur écriture.
//!
//! ## Dépendances admises
//! - `unleash-domain` et `unleash-protocol` (identités, horloge, empreintes `SHA-256`,
//!   canonisation `RFC 8785`, projection d'erreurs IPC).
//! - `reqwest` (`rustls`, sans features par défaut), `tokio`, `serde`, `serde_json`, `sha2`,
//!   `hex`, `base64`, `getrandom`, `subtle`, `secrecy`, `zeroize`, `thiserror`, `tracing`, `url`, `uuid`.
//! - Aucun état métier alternatif, aucun accès `SQLite` (`rusqlite`/`sqlx`), ni dépendance vers
//!   `unleash-store`, `unleash-daemon` ou `unleash-client`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod http;
pub mod oauth;
pub mod policy;
pub mod providers;
pub mod types;

pub use oauth::{
    DEFAULT_AUTH_SESSION_TTL_MS, LoopbackCallbackListener, LoopbackHost, OAuthAuthorizationCode,
    OAuthAuthorizationConfig, OAuthTokenSet, PkceAuthorizationSession, build_authorization_url,
    exchange_authorization_code, generate_pkce_session, refresh_access_token,
    validate_loopback_redirect_uri, verify_oauth_callback,
};
pub use policy::{
    ABSOLUTE_MAX_DOCUMENT_BYTES, DEFAULT_MAX_DOCUMENT_BYTES, EndpointSecurityPolicy,
    ExternalToolInvocationClaim, HttpTimeouts, authorize_grant_operation,
    evaluate_external_tool_claim, redact_url, validate_remote_id, validate_write_request,
};
pub use providers::{
    BoxFuture, ConnectorConfig, DocumentConnector, GoogleDriveConnector, NotionConnector,
    OneDriveConnector, SystemConnectorClock,
};
pub use types::{
    CaptureConsistency, ClientProfile, ConnectorCapability, ConnectorError, ConnectorGrant,
    ConnectorProvider, ConnectorSecret, DocumentListPage, DocumentMetadata, DocumentPayload,
    DocumentProvenance, DocumentTargetRequest, ListDocumentsRequest, PrincipalSubjectType,
    ProviderPrincipalBinding, ReadDocumentRequest, WriteDocumentRequest, WriteDocumentResult,
};
