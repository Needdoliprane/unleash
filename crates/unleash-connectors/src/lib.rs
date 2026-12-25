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
//!   `ring` (`OIDC`/`JWKS`), `base64`, `getrandom`, `subtle`, `secrecy`, `zeroize`, `thiserror`,
//!   `tracing`, `url`.
//! - Aucun état métier alternatif, aucun accès `SQLite` (`rusqlite`/`sqlx`), ni dépendance vers
//!   `unleash-store`, `unleash-daemon` ou `unleash-client`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod http;
pub mod oauth;
pub mod policy;
pub mod providers;
pub mod transit_kms;
pub mod types;

pub use oauth::{
    DEFAULT_AUTH_SESSION_TTL_MS, LoopbackCallbackListener, LoopbackHost, OAuthAuthorizationCode,
    OAuthAuthorizationConfig, OAuthTokenSet, OidcJwkSet, OidcPublicKey, OidcValidationConfig,
    PkceAuthorizationSession, ValidatedOidcIdentity, build_authorization_url,
    check_required_scopes, exchange_authorization_code, fetch_oidc_jwks, generate_pkce_session,
    generate_pkce_session_with_ttl, oauth_error_from_callback_url, parse_scope_list,
    refresh_access_token, resolve_effective_client_profile, validate_loopback_redirect_uri,
    validate_oidc_id_token, validate_oidc_refresh_id_token, verify_oauth_callback,
};
pub use policy::{
    ABSOLUTE_MAX_DOCUMENT_BYTES, DEFAULT_MAX_DOCUMENT_BYTES, EndpointSecurityPolicy,
    ExternalToolInvocationClaim, HttpTimeouts, authorize_grant_operation,
    evaluate_external_tool_claim, redact_url, validate_remote_id, validate_write_request,
};
pub use providers::{
    BoxFuture, ConnectorConfig, DamActorContext, DamAuditEntry, DamAuditEventKind,
    DamAuthzCheckResponse, DamAuthzDecision, DamAuthzTuple, DamCapabilitiesResponse,
    DamExecutionRecord, DamExecutionRecordState, DamGrantExecuteInput, DamGrantExecutionLedger,
    DamGrantExecutionOutcome, DamGrantOperation, DamGrantProposal, DamMandatedGrant,
    DamServiceLimits, DamWorkspaceCapabilitiesResponse, DocumentConnector, GoogleDriveConnector,
    McpAccountProbeConfig, NotionConnector, OVPT_DAM_AUDIENCE, OVPT_DAM_CONTRACT,
    OVPT_DAM_DEFAULT_SIGNATURE_TTL_SECS, OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM, OVPT_DAM_INTEGRATION_ID,
    OVPT_DAM_MAX_AUTHZ_TUPLES, OVPT_DAM_MAX_CLOCK_SKEW_SECS, OVPT_DAM_MAX_RESPONSE_BYTES,
    OVPT_DAM_MAX_SIGNATURE_WINDOW_SECS, OidcIdentityProbeInput, OneDriveConnector, OvptDamConfig,
    OvptDamConnector, OvptDamEndpointPolicy, SystemConnectorClock, verify_mcp_account_probe,
    verify_no_storage_credentials,
};
pub use transit_kms::{
    DEFAULT_K8S_SA_TOKEN_PATH, OPENBAO_TRANSIT_CIPHERTEXT_PREFIX,
    OPENBAO_TRANSIT_MAX_PLAINTEXT_BYTES, OPENBAO_TRANSIT_MAX_RESPONSE_BYTES, OpenBaoTransitClient,
    OpenBaoTransitConfig,
};
pub use types::{
    CaptureConsistency, ClientProfile, ConnectorCapability, ConnectorError, ConnectorGrant,
    ConnectorProvider, ConnectorSecret, DocumentChangesPage, DocumentListPage, DocumentMetadata,
    DocumentPayload, DocumentProvenance, DocumentTargetRequest, ListChangesRequest,
    ListDocumentsRequest, McpAccountObservation, PrincipalSubjectType, ProviderAccountObservation,
    ProviderPrincipalBinding, ReadDocumentRequest, WriteDocumentRequest, WriteDocumentResult,
};
