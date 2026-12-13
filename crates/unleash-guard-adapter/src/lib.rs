// SPDX-License-Identifier: Apache-2.0
//! # unleash-guard-adapter
//!
//! Responsabilité exclusive : Adaptateur HTTP/HTTPS versionné du contrat [`unleash_action_broker::GuardPort`]
//! (`F017`, `ADR-10`, `REQ-SEC-007`..`REQ-SEC-012`) communiquant avec un service AI-Guard
//! selon un protocole JSON canonique fermé et fail-closed.
//!
//! ## Dépendances admises
//! - `unleash-domain`, `unleash-protocol`, `unleash-action-broker`.
//! - `reqwest` (`rustls` sans features par défaut), `serde`, `serde_json`, `serde_jcs`,
//!   `sha2`, `subtle`, `hex`, `secrecy`, `zeroize`, `thiserror`, `tokio`, `tracing`,
//!   `url`, `uuid`, `getrandom`.
//! - Aucune dépendance vers `rusqlite`, `sqlx`, `unleash-store`, `unleash-daemon`, `unleash-client`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod adapter;
pub mod config;
pub mod error;
pub mod wire;

pub use adapter::HttpGuardAdapter;
pub use config::{
    APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION,
    DEFAULT_MAX_RESPONSE_BYTES, GuardAdapterConfig, GuardAdapterConfigBuilder,
    MAX_ALLOWED_RESPONSE_BYTES,
};
pub use error::GuardAdapterError;
pub use wire::{
    ApprovalResolutionV1_1, GUARD_AUDIT_RESPONSE_HMAC_DOMAIN,
    GUARD_CAPABILITIES_RESPONSE_HMAC_DOMAIN, GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN,
    GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN, GUARD_HEALTH_RESPONSE_HMAC_DOMAIN,
    GUARD_HEALTH_RESPONSE_V1_1_HMAC_DOMAIN, GUARD_POLICY_SUMMARY_RESPONSE_HMAC_DOMAIN,
    GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN, GuardCapabilitiesBodyV1,
    GuardEvaluateRequest as WireGuardEvaluateRequest, GuardEvaluateRequestV1_1,
    GuardEvaluateResponse, GuardEvaluateResponseV1_1, GuardHealthResponse, GuardHealthResponseV1_1,
    IsolationRequirementsV1_1, MAX_WIRE_RESOURCES, MAX_WIRE_VERB_LEN, ReasonEntryV1_1, SubjectV1_1,
    WireAuditReferenceResponse, WireCapabilitiesResponse, WireGuardDecision, WireGuardErrorDetail,
    WireGuardErrorResponse, WireHealthStatus, WirePolicySummaryResponse, WireRevocationAuditStatus,
    WireRevocationRequest, WireRevocationResponse, hmac_sha256_hex, hmac_sha256_hex_with_domain,
    parse_revocation_subject, sanitize_attributes, verify_hmac_sha256_hex,
    verify_hmac_sha256_hex_with_domain,
};
