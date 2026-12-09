// SPDX-License-Identifier: Apache-2.0
//! Explicit Context v2 (`unleash.context.v2`) validation, lineage enforcement,
//! pre-network remote-continuation rejection, and deterministic serialization.
//!
//! Realizes `REQ-MODEL-010` (`T-F012-010`): all model requests execute in
//! `explicit_unleash_history` mode, rejecting `previous_response_id`,
//! `conversation`, `conversation_id`, `thread_id`, `session_id`, and equivalents
//! across normal request fields and nested provider extensions before network.

mod reconstruct;
mod schema;
mod validate;

pub use reconstruct::{
    DurableHistoryItem, ExplicitContextBuildInput, reconstruct_explicit_context,
};
pub use schema::{
    CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY, CONTEXT_SCHEMA_VERSION_V2, ContextLineageStatus,
    ContextManifest, ContextSegment, DependencyManifestRef, LineageKind, LineageSource,
    OpaqueMetadata, PolicyRef, SegmentAvailability, SegmentKind, SegmentLineage, SegmentSelection,
    SegmentTrust,
};
pub(crate) use validate::merge_safe_extensions;
pub use validate::{
    AllowedDestinations, ContextDataPolicy, ContextResolutionEnv, ContextValidationTarget,
    DeclassificationDecision, ExcludedSegmentRecord, ProviderRequestOptions, RecordedManifestState,
    RemoteCorrelationMetadata, RetentionWindow, SerializedContextItem, SerializedSegmentPayload,
    StoredContent, ValidatedExplicitContext, VerificationMode, reject_remote_continuation_in_json,
    validate_and_serialize_context_v2, validate_provider_request_options,
};

use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};

/// Maximum JSON nesting depth scanned when validating provider options and extensions.
pub const MAX_JSON_INSPECTION_DEPTH: usize = 32;

/// Maximum serialized byte size allowed when parsing `ProviderRequestOptions` from JSON.
pub const MAX_OPTIONS_JSON_BYTES: usize = 524_288;

/// Maximum number of top-level keys permitted in `provider_extensions`.
pub const MAX_PROVIDER_EXTENSIONS: usize = 256;

/// Maximum number of segments allowed in one `ContextManifest`.
pub const MAX_MANIFEST_SEGMENTS: usize = 4_096;

/// Maximum lineage graph traversal depth when verifying acyclicity and policy inheritance.
pub const MAX_LINEAGE_DEPTH: usize = 256;

/// Errors returned by pre-network Context v2 validation, anti-continuation checks,
/// lineage/policy verification, and explicit context serialization.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ContextV2Error {
    /// A forbidden remote continuation field (`previous_response_id`, `conversation`,
    /// `conversation_id`, `thread_id`, `session_id`, or equivalent) was present in
    /// request options or nested provider extensions.
    #[error("remote context continuation reference forbidden at '{field_path}' (key '{key}')")]
    RemoteContextReferenceForbidden {
        /// Path where the forbidden field was detected.
        field_path: String,
        /// Exact key name detected.
        key: String,
    },

    /// The manifest declared a `context_mode` other than `explicit_unleash_history`.
    #[error("forbidden or unsupported context_mode '{mode}' (expected 'explicit_unleash_history')")]
    UnsupportedContextMode {
        /// Context mode found in the manifest.
        mode: String,
    },

    /// The manifest schema version is not `unleash.context.v2` (e.g. a `v1` archive).
    #[error(
        "unsupported context version '{found}' (expected 'unleash.context.v2', no v1 conversion)"
    )]
    UnsupportedSchemaVersion {
        /// Schema version found in the manifest.
        found: String,
    },

    /// Context lineage, content bytes, or `provider_opaque` dependencies are incomplete,
    /// missing, purged, cyclic, or invalidated by compaction or re-serialization.
    #[error("context lineage incomplete: {reason}")]
    ContextLineageIncomplete {
        /// Diagnostic reason (contains no secrets).
        reason: String,
    },

    /// Data policies, locality, destination, retention, or declassification rules conflict.
    #[error("data policy conflict: {reason}")]
    DataPolicyConflict {
        /// Diagnostic reason (contains no secrets).
        reason: String,
    },

    /// Declassification lacks required human authorization.
    #[error("declassification authority required: {reason}")]
    DeclassificationAuthorityRequired {
        /// Diagnostic reason.
        reason: String,
    },

    /// Manifest or options violate closed structural schema constraints or bounds.
    #[error("invalid context v2 manifest or options: {reason}")]
    InvalidManifest {
        /// Diagnostic reason.
        reason: String,
    },

    /// Canonical RFC 8785 serialization or SHA-256 digest computation failed.
    #[error("canonical context digest error: {0}")]
    CanonicalDigest(String),
}

impl ContextV2Error {
    /// Canonical `ReasonCode` associated with this Context v2 error.
    #[must_use]
    pub const fn reason_code(&self) -> ReasonCode {
        match self {
            Self::RemoteContextReferenceForbidden { .. } | Self::UnsupportedContextMode { .. } => {
                ReasonCode::RemoteContextReferenceForbidden
            }
            Self::UnsupportedSchemaVersion { .. } | Self::ContextLineageIncomplete { .. } => {
                ReasonCode::ContextLineageIncomplete
            }
            Self::DataPolicyConflict { .. } => ReasonCode::DataPolicyConflict,
            Self::DeclassificationAuthorityRequired { .. } => {
                ReasonCode::DeclassificationAuthorityRequired
            }
            Self::InvalidManifest { .. } | Self::CanonicalDigest(_) => ReasonCode::ContractRejected,
        }
    }

    /// Canonical IPC `ErrorCode` associated with this Context v2 error.
    #[must_use]
    pub const fn error_code(&self) -> ErrorCode {
        self.reason_code().error_code()
    }

    /// Canonical IPC `RetryClass` associated with this Context v2 error.
    #[must_use]
    pub const fn retry_class(&self) -> RetryClass {
        self.reason_code().default_retry_class()
    }
}
