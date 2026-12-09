// SPDX-License-Identifier: Apache-2.0
//! Pre-network anti-continuation guard, policy intersection, `provider_opaque`
//! verification, and deterministic explicit payload serialization for Context v2.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unleash_domain::{DataLocality, ManifestId, Sha256Digest, TimestampMs};
use unleash_protocol::{canonical_sha256, parse_json_value_strict};

use super::schema::{
    CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY, CONTEXT_SCHEMA_VERSION_V2, ContextLineageStatus,
    ContextManifest, ContextSegment, LineageSource, PolicyRef, SegmentAvailability, SegmentKind,
    SegmentSelection, SegmentTrust, deserialize_prefixed_sha256, is_valid_bounded_text,
};
use super::{
    ContextV2Error, MAX_JSON_INSPECTION_DEPTH, MAX_LINEAGE_DEPTH, MAX_OPTIONS_JSON_BYTES,
    MAX_PROVIDER_EXTENSIONS,
};

const MAX_INSPECTED_JSON_NODES: usize = 16_384;

/// Allowed destination constraint for a `ContextDataPolicy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AllowedDestinations {
    /// Strictly local execution only; no remote transfer allowed.
    LocalOnly,
    /// Only explicitly listed destination identifiers are permitted.
    Specific {
        /// Allowed destination or provider profile identifiers.
        destinations: BTreeSet<String>,
    },
    /// Any approved remote destination is allowed (subject to ACL and retention).
    AnyApprovedRemote,
}

/// Retention bounds for a copy category (`min_retention_ms <= max_retention_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionWindow {
    /// Minimum mandatory retention duration in milliseconds.
    pub min_retention_ms: Option<u64>,
    /// Maximum permitted retention duration in milliseconds.
    pub max_retention_ms: Option<u64>,
}

impl RetentionWindow {
    fn validate(self, label: &str) -> Result<(), ContextV2Error> {
        if let (Some(min_ms), Some(max_ms)) = (self.min_retention_ms, self.max_retention_ms)
            && min_ms > max_ms
        {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "incompatible {label} retention bounds: min {min_ms}ms > max {max_ms}ms"
                ),
            });
        }
        Ok(())
    }

    fn intersect(self, other: Self, label: &str) -> Result<Self, ContextV2Error> {
        self.validate(label)?;
        other.validate(label)?;
        let min_retention_ms = match (self.min_retention_ms, other.min_retention_ms) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (Some(val), None) | (None, Some(val)) => Some(val),
            (None, None) => None,
        };
        let max_retention_ms = match (self.max_retention_ms, other.max_retention_ms) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(val), None) | (None, Some(val)) => Some(val),
            (None, None) => None,
        };
        let combined = Self {
            min_retention_ms,
            max_retention_ms,
        };
        combined.validate(label)?;
        Ok(combined)
    }

    fn is_no_weaker_than(self, ancestor: Self, label: &str) -> Result<(), ContextV2Error> {
        self.validate(label)?;
        ancestor.validate(label)?;
        if let Some(anc_min) = ancestor.min_retention_ms {
            let ok = self
                .min_retention_ms
                .is_some_and(|seg_min| seg_min >= anc_min);
            if !ok {
                return Err(ContextV2Error::DataPolicyConflict {
                    reason: format!(
                        "{label} min_retention relaxes inherited minimum ({anc_min}ms)"
                    ),
                });
            }
        }
        if let Some(anc_max) = ancestor.max_retention_ms {
            let ok = self
                .max_retention_ms
                .is_some_and(|seg_max| seg_max <= anc_max);
            if !ok {
                return Err(ContextV2Error::DataPolicyConflict {
                    reason: format!(
                        "{label} max_retention relaxes inherited maximum ({anc_max}ms)"
                    ),
                });
            }
        }
        Ok(())
    }

    fn check_duration(self, observed_ms: u64, label: &str) -> Result<(), ContextV2Error> {
        if let Some(min_ms) = self.min_retention_ms
            && observed_ms < min_ms
        {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!("{label} retention {observed_ms}ms below min {min_ms}ms"),
            });
        }
        if let Some(max_ms) = self.max_retention_ms
            && observed_ms > max_ms
        {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!("{label} retention {observed_ms}ms exceeds maximum {max_ms}ms"),
            });
        }
        Ok(())
    }
}

/// Immutable versioned `ContextDataPolicy` referenced by `PolicyRef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextDataPolicy {
    /// Exact immutable policy reference (`{ id, version, digest }`).
    pub policy_ref: PolicyRef,
    /// Locality constraint (`local_only` or `approved_remote`).
    pub locality: DataLocality,
    /// Permitted destinations.
    pub allowed_destinations: AllowedDestinations,
    /// Authorized ACL principals (empty = unrestricted by principal check).
    #[serde(default)]
    pub acl_principals: BTreeSet<String>,
    /// Local copy retention constraints.
    #[serde(default)]
    pub local_retention: RetentionWindow,
    /// Provider-side copy retention constraints.
    #[serde(default)]
    pub provider_retention: RetentionWindow,
    /// True if this policy version was revoked.
    #[serde(default)]
    pub revoked: bool,
}

impl ContextDataPolicy {
    /// Construct a `local_only` policy with default empty ACL and retention windows.
    #[must_use]
    pub fn local_only(policy_ref: PolicyRef) -> Self {
        Self {
            policy_ref,
            locality: DataLocality::LocalOnly,
            allowed_destinations: AllowedDestinations::LocalOnly,
            acl_principals: BTreeSet::new(),
            local_retention: RetentionWindow::default(),
            provider_retention: RetentionWindow::default(),
            revoked: false,
        }
    }

    /// Construct an `approved_remote` policy with explicit destination constraints.
    #[must_use]
    pub fn approved_remote(
        policy_ref: PolicyRef,
        allowed_destinations: AllowedDestinations,
    ) -> Self {
        Self {
            policy_ref,
            locality: DataLocality::ApprovedRemote,
            allowed_destinations,
            acl_principals: BTreeSet::new(),
            local_retention: RetentionWindow::default(),
            provider_retention: RetentionWindow::default(),
            revoked: false,
        }
    }

    /// Construct a permissive `approved_remote` policy allowing any approved destination.
    #[must_use]
    pub fn public_approved_remote(policy_ref: PolicyRef) -> Self {
        Self::approved_remote(policy_ref, AllowedDestinations::AnyApprovedRemote)
    }
}

/// Immutable human declassification record (`RecordDeclassificationDecision`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclassificationDecision {
    /// Exact versioned reference to this decision.
    pub decision_ref: PolicyRef,
    /// Must be `true` (only an authorized human principal may declassify).
    pub authorized_by_human: bool,
    /// Principal who engaged the decision.
    pub principal_id: String,
    /// Source policies covered before declassification.
    pub before_policy_refs: Vec<PolicyRef>,
    /// Resulting policy reference after declassification.
    pub after_policy_ref: PolicyRef,
    /// Exact SHA-256 digest of the target segment content.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub target_content_digest: Sha256Digest,
    /// Approved destination identifiers under this decision.
    pub allowed_destinations: BTreeSet<String>,
    /// Expiration timestamp in UTC milliseconds.
    pub valid_until_ms: TimestampMs,
    /// True if the decision has been revoked.
    pub revoked: bool,
}

/// Stored segment or opaque bytes in the resolution environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredContent {
    /// Exact stored content bytes.
    pub bytes: Vec<u8>,
    /// Optional content reference key (e.g. `opaque_metadata.content_ref`).
    pub content_ref: Option<String>,
    /// Whether this object was purged.
    pub purged: bool,
    /// Whether access to this object was revoked.
    pub revoked: bool,
}

impl StoredContent {
    /// Construct available non-purged, non-revoked content bytes.
    #[must_use]
    pub fn available(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            content_ref: None,
            purged: false,
            revoked: false,
        }
    }

    /// Construct available encrypted/opaque content bytes under a `content_ref`.
    #[must_use]
    pub fn opaque(content_ref: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            content_ref: Some(content_ref.into()),
            purged: false,
            revoked: false,
        }
    }
}

/// Recorded state of an ancestor/dependency manifest pinned by `provider_opaque`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedManifestState {
    /// Manifest UUID.
    pub manifest_id: ManifestId,
    /// Original immutable manifest digest when recorded.
    pub original_digest: Sha256Digest,
    /// Current re-serialized digest (differs if compaction or re-serialization modified it).
    pub current_reserialized_digest: Sha256Digest,
    /// True if an earlier turn in this manifest lineage was compacted or re-serialized.
    pub compacted_or_reserialized: bool,
    /// True if any dependency in this manifest was excluded, purged, or revoked.
    pub has_excluded_or_purged_dependency: bool,
}

impl RecordedManifestState {
    /// Construct an intact, uncompacted dependency manifest record.
    #[must_use]
    pub fn intact(manifest_id: ManifestId, digest: Sha256Digest) -> Self {
        Self {
            manifest_id,
            original_digest: digest,
            current_reserialized_digest: digest,
            compacted_or_reserialized: false,
            has_excluded_or_purged_dependency: false,
        }
    }
}

/// Strictness mode for content-byte and synthetic-fixture verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerificationMode {
    /// Production strict verification: requires stored bytes, exact `payload_hash`,
    /// known dependency manifests, and qualified opaque protocol references.
    #[default]
    Strict,
    /// Strict verification of segment bytes, lineage, policies, and opaque dependencies,
    /// without requiring `manifest.payload_hash` to match pre-serialization placeholders.
    StrictAllowingSyntheticPayloadHash,
    /// Structural and policy verification for synthetic dossier fixtures whose regular
    /// segment bytes and `payload_hash` are placeholders (`provider_opaque` bytes still required).
    SyntheticFixture,
}

/// Pure in-memory resolution environment for Context v2 validation (zero I/O).
#[derive(Debug, Clone, Default)]
pub struct ContextResolutionEnv {
    /// Registered immutable `ContextDataPolicy` versions keyed by `(id, version)`.
    pub policies: BTreeMap<(String, u64), ContextDataPolicy>,
    /// Registered immutable `DeclassificationDecision` records keyed by `(id, version)`.
    pub declassifications: BTreeMap<(String, u64), DeclassificationDecision>,
    /// Stored bytes for regular segments keyed by `(source_ref, source_revision)`.
    pub segment_contents: BTreeMap<(String, String), StoredContent>,
    /// Stored bytes for `provider_opaque` segments keyed by `content_ref`.
    pub opaque_contents: BTreeMap<String, StoredContent>,
    /// Known ancestor manifest states keyed by `ManifestId`.
    pub known_manifests: BTreeMap<ManifestId, RecordedManifestState>,
    /// Sources known to be purged or revoked `(source_ref, source_revision)`.
    pub purged_or_revoked_sources: BTreeSet<(String, String)>,
    /// External transitive lineage edges beyond segments present in the manifest.
    pub external_lineage: BTreeMap<(String, String), Vec<LineageSource>>,
    /// Qualified opaque protocol references keyed by `(id, version)`.
    pub qualified_opaque_protocols: BTreeMap<(String, u64), PolicyRef>,
    /// Strictness mode controlling byte/hash/dependency checks.
    pub verification_mode: VerificationMode,
}

impl ContextResolutionEnv {
    /// Construct a production strict resolution environment.
    #[must_use]
    pub fn strict() -> Self {
        Self {
            verification_mode: VerificationMode::Strict,
            ..Self::default()
        }
    }

    /// Construct a strict resolution environment accepting input manifests whose
    /// `payload_hash` is computed/re-bound by serialization.
    #[must_use]
    pub fn strict_manifest_input() -> Self {
        Self {
            verification_mode: VerificationMode::StrictAllowingSyntheticPayloadHash,
            ..Self::default()
        }
    }

    /// Construct a synthetic fixture verification environment (no regular segment bytes required).
    #[must_use]
    pub fn synthetic_fixture() -> Self {
        Self {
            verification_mode: VerificationMode::SyntheticFixture,
            ..Self::default()
        }
    }

    /// Register an immutable data policy version.
    pub fn register_policy(&mut self, policy: ContextDataPolicy) {
        self.policies.insert(
            (policy.policy_ref.id.clone(), policy.policy_ref.version),
            policy,
        );
    }

    /// Register a human declassification decision.
    pub fn register_declassification(&mut self, decision: DeclassificationDecision) {
        self.declassifications.insert(
            (
                decision.decision_ref.id.clone(),
                decision.decision_ref.version,
            ),
            decision,
        );
    }

    /// Register retained content bytes for a regular segment `(source_ref, source_revision)`.
    ///
    /// Preserves existing purged/revoked tombstones so durable deletion is never overwritten.
    pub fn register_segment_bytes(
        &mut self,
        source_ref: &str,
        source_revision: &str,
        bytes: Vec<u8>,
    ) {
        let key = (source_ref.to_owned(), source_revision.to_owned());
        if self
            .segment_contents
            .get(&key)
            .is_some_and(|existing| existing.purged || existing.revoked)
        {
            return;
        }
        self.segment_contents
            .insert(key, StoredContent::available(bytes));
    }

    /// Register retained opaque bytes for a `provider_opaque` segment under `content_ref`.
    ///
    /// Preserves existing purged/revoked tombstones so durable deletion is never overwritten.
    pub fn register_opaque_bytes(&mut self, content_ref: &str, bytes: Vec<u8>) {
        if self
            .opaque_contents
            .get(content_ref)
            .is_some_and(|existing| existing.purged || existing.revoked)
        {
            return;
        }
        self.opaque_contents.insert(
            content_ref.to_owned(),
            StoredContent::opaque(content_ref, bytes),
        );
    }

    /// Register a recorded dependency manifest state.
    pub fn register_manifest_state(&mut self, state: RecordedManifestState) {
        self.known_manifests.insert(state.manifest_id, state);
    }

    /// Register a qualified `provider_opaque` protocol reference.
    pub fn register_opaque_protocol(&mut self, protocol_ref: PolicyRef) {
        self.qualified_opaque_protocols.insert(
            (protocol_ref.id.clone(), protocol_ref.version),
            protocol_ref,
        );
    }
}

/// Target call profile and locality parameters checked before network dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextValidationTarget {
    /// Target provider profile reference (must match manifest and opaque blocks).
    pub provider_profile_ref: String,
    /// Qualified dialect reference (e.g. `"openai_responses/1"`).
    pub dialect_ref: String,
    /// Target model identifier.
    pub model_id: String,
    /// Destination identifier checked against policy `allowed_destinations`.
    pub destination_id: String,
    /// Target execution locality (`local_only` or `approved_remote`).
    pub target_locality: DataLocality,
    /// Optional executing principal checked against ACL constraints.
    pub principal_id: Option<String>,
    /// Declared provider retention window in milliseconds, if known.
    pub provider_retention_ms: Option<u64>,
    /// Current evaluation time in UTC milliseconds.
    pub now_ms: TimestampMs,
}

/// Local-only observation/correlation metadata from prior provider responses.
///
/// Stale or missing remote IDs remain permitted strictly inside this local record for
/// crash correlation and reconciliation; they are never serialized into outgoing requests.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteCorrelationMetadata {
    /// Last observed remote response identifier (local correlation only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_provider_response_id: Option<String>,
    /// Last observed remote conversation/thread identifier (local correlation only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_provider_conversation_id: Option<String>,
    /// Observed provider request IDs from prior attempts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_provider_request_ids: Vec<String>,
    /// Arbitrary local observation key-value map (never serialized to providers).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub local_observations: BTreeMap<String, String>,
}

/// Closed normal request options plus provider-native extension map.
///
/// Any continuation field (`previous_response_id`, `conversation`, `conversation_id`,
/// `thread_id`, `session_id`, or equivalent) in normal options or nested extensions
/// fails closed pre-network with `RemoteContextReferenceForbidden`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRequestOptions {
    /// Optional output token limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Explicit provider storage flag (`OpenAI` Responses requires `false` under `Q-07`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Optional streaming toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// Forbidden continuation field in normal options (rejected pre-network when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_response_id: Option<String>,
    /// Forbidden continuation field in normal options (rejected pre-network when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<Value>,
    /// Forbidden continuation field in normal options (rejected pre-network when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Forbidden continuation field in normal options (rejected pre-network when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Forbidden continuation field in normal options (rejected pre-network when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Native provider extensions (recursively scanned to bounded depth).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_extensions: BTreeMap<String, Value>,
}

impl ProviderRequestOptions {
    /// Strictly parse `ProviderRequestOptions` from a JSON string, rejecting duplicate keys
    /// and any forbidden continuation keys (even if set to `null`).
    ///
    /// # Errors
    /// Returns [`ContextV2Error::RemoteContextReferenceForbidden`] on any continuation field,
    /// or [`ContextV2Error::InvalidManifest`] on malformed JSON or unknown fields.
    pub fn from_json_str(raw: &str) -> Result<Self, ContextV2Error> {
        if raw.len() > MAX_OPTIONS_JSON_BYTES {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("request options exceed {MAX_OPTIONS_JSON_BYTES} bytes"),
            });
        }
        let value =
            parse_json_value_strict(raw).map_err(|err| ContextV2Error::InvalidManifest {
                reason: err.to_string(),
            })?;
        Self::from_json_value(&value)
    }

    /// Strictly parse `ProviderRequestOptions` from a JSON [`Value`], rejecting any
    /// forbidden continuation keys in normal fields or nested extensions.
    ///
    /// # Errors
    /// Returns [`ContextV2Error::RemoteContextReferenceForbidden`] or
    /// [`ContextV2Error::InvalidManifest`].
    pub fn from_json_value(value: &Value) -> Result<Self, ContextV2Error> {
        reject_remote_continuation_in_json(value, "options")?;
        let parsed: Self = serde_json::from_value(value.clone()).map_err(|err| {
            ContextV2Error::InvalidManifest {
                reason: err.to_string(),
            }
        })?;
        validate_provider_request_options(&parsed)?;
        Ok(parsed)
    }
}

/// Canonical exclusion record in the prepared explicit context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExcludedSegmentRecord {
    /// Segment identifier.
    pub id: String,
    /// Segment kind.
    pub kind: SegmentKind,
    /// Source reference identifier.
    pub source_ref: String,
    /// Non-empty exclusion reason.
    pub reason: String,
    /// Effective data policy carried by the excluded segment, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_data_policy_ref: Option<PolicyRef>,
}

/// Explicit serialized payload bytes for one included segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "snake_case", deny_unknown_fields)]
pub enum SerializedSegmentPayload {
    /// Portable UTF-8 content reconstructed from durable Unleash storage.
    Utf8 {
        /// UTF-8 segment text.
        text: String,
    },
    /// Qualified `provider_opaque` bytes bound to exact provider profile and dialect.
    ProviderOpaqueBytes {
        /// Exact owning provider profile reference.
        provider_profile_ref: String,
        /// Exact owning dialect reference.
        dialect_ref: String,
        /// Content reference key.
        content_ref: String,
        /// Protocol purpose.
        protocol_purpose: String,
        /// Lowercase hex encoding of exact encrypted/opaque bytes.
        opaque_hex: String,
    },
}

/// One deterministically serialized included item in the explicit context payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SerializedContextItem {
    /// Segment identifier.
    pub id: String,
    /// Segment kind.
    pub kind: SegmentKind,
    /// Segment trust level.
    pub trust: SegmentTrust,
    /// Source object reference.
    pub source_ref: String,
    /// Source revision.
    pub source_revision: String,
    /// Verified SHA-256 digest of the segment content.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub content_hash: Sha256Digest,
    /// Explicit portable or provider-opaque payload.
    pub payload: SerializedSegmentPayload,
}

/// Validated, deterministically serialized Context v2 bundle ready for transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedExplicitContext {
    /// Validated `ContextManifest` (`unleash.context.v2`).
    pub manifest: ContextManifest,
    /// Verified canonical RFC 8785 + SHA-256 digest of `manifest`.
    pub manifest_digest: Sha256Digest,
    /// Validated target execution locality (`local_only` or `approved_remote`).
    pub target_locality: DataLocality,
    /// Validated target provider profile reference.
    pub target_provider_profile_ref: String,
    /// Validated target dialect reference (e.g. `"openai_responses/1"`).
    pub target_dialect_ref: String,
    /// Ordered explicit items included in the outgoing payload.
    pub items: Vec<SerializedContextItem>,
    /// Canonical list of excluded segments and their reasons.
    pub exclusions: Vec<ExcludedSegmentRecord>,
    /// Verified canonical RFC 8785 + SHA-256 digest of `explicit_payload_json`.
    pub payload_digest: Sha256Digest,
    /// Deterministic JSON representation of the explicit payload (zero continuation fields).
    pub explicit_payload_json: Value,
    /// Local-only correlation metadata (never serialized into outgoing payloads).
    pub local_correlation: Option<RemoteCorrelationMetadata>,
}

fn is_openai_responses_dialect(dialect: &str) -> bool {
    dialect == "openai_responses" || dialect.starts_with("openai_responses/")
}

fn is_anthropic_messages_dialect(dialect: &str) -> bool {
    dialect == "anthropic_messages" || dialect.starts_with("anthropic_messages/")
}

impl ValidatedExplicitContext {
    /// Validated target execution locality for this context bundle.
    #[must_use]
    pub const fn target_locality(&self) -> DataLocality {
        self.target_locality
    }

    /// Validated target dialect reference for this context bundle.
    #[must_use]
    pub fn target_dialect_ref(&self) -> &str {
        &self.target_dialect_ref
    }

    /// Validated target provider profile reference for this context bundle.
    #[must_use]
    pub fn target_provider_profile_ref(&self) -> &str {
        &self.target_provider_profile_ref
    }

    fn verify_target_dialect_and_opaque_blocks(
        &self,
        expected_dialect_family: &str,
        dialect_matches: fn(&str) -> bool,
    ) -> Result<(), ContextV2Error> {
        if !dialect_matches(&self.target_dialect_ref) {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "context target dialect '{}' is incompatible with {expected_dialect_family}",
                    self.target_dialect_ref
                ),
            });
        }
        if self.target_provider_profile_ref != self.manifest.provider_profile_ref {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "context target profile '{}' mismatches manifest profile '{}'",
                    self.target_provider_profile_ref, self.manifest.provider_profile_ref
                ),
            });
        }
        for item in &self.items {
            if let SerializedSegmentPayload::ProviderOpaqueBytes {
                provider_profile_ref,
                dialect_ref,
                ..
            } = &item.payload
                && (provider_profile_ref != &self.target_provider_profile_ref
                    || dialect_ref != &self.target_dialect_ref
                    || !dialect_matches(dialect_ref))
            {
                return Err(ContextV2Error::DataPolicyConflict {
                    reason: format!(
                        "opaque '{}' ({provider_profile_ref}/{dialect_ref}) rejected on dialect",
                        item.id
                    ),
                });
            }
        }
        Ok(())
    }

    /// Serialize the validated explicit history into an `OpenAI` Responses JSON request body.
    ///
    /// Enforces `store = false` (`Q-07`), validates target dialect and opaque blocks, checks
    /// `options` and nested extensions for forbidden continuation fields, and scans the body.
    ///
    /// # Errors
    /// Returns [`ContextV2Error`] if dialect/opaque blocks mismatch, `options` contain
    /// continuation keys, `store = true`, `model` mismatches, or extensions overwrite keys.
    pub fn to_openai_responses_body(
        &self,
        model: &str,
        options: &ProviderRequestOptions,
    ) -> Result<Value, ContextV2Error> {
        validate_provider_request_options(options)?;
        self.verify_target_dialect_and_opaque_blocks(
            "OpenAI Responses",
            is_openai_responses_dialect,
        )?;
        if options.store == Some(true) {
            return Err(ContextV2Error::InvalidManifest {
                reason: "OpenAI Responses requires store=false".to_owned(),
            });
        }
        if self.manifest.model_id != model {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!(
                    "manifest model '{}' does not match target model '{model}'",
                    self.manifest.model_id
                ),
            });
        }
        let (instructions, input_items) = format_openai_items(&self.items);
        let mut body = Map::new();
        body.insert("model".to_owned(), Value::String(model.to_owned()));
        if !instructions.is_empty() {
            body.insert("instructions".to_owned(), Value::String(instructions));
        }
        body.insert("input".to_owned(), Value::Array(input_items));
        body.insert(
            "stream".to_owned(),
            Value::Bool(options.stream.unwrap_or(true)),
        );
        body.insert("store".to_owned(), Value::Bool(false));
        body.insert(
            "max_output_tokens".to_owned(),
            json!(options.max_output_tokens.unwrap_or(256)),
        );
        merge_safe_extensions(
            &mut body,
            &options.provider_extensions,
            &[
                "model",
                "instructions",
                "input",
                "stream",
                "store",
                "max_output_tokens",
            ],
        )?;
        let result = Value::Object(body);
        reject_remote_continuation_in_json(&result, "openai_responses.body")?;
        Ok(result)
    }

    /// Serialize the validated explicit history into an Anthropic Messages JSON request body.
    ///
    /// Enforces Anthropic Messages dialect & opaque block binding, validates `options` and
    /// nested extensions for forbidden continuation fields, and scans the resulting body.
    ///
    /// # Errors
    /// Returns [`ContextV2Error`] if dialect/opaque blocks mismatch, `options` contain
    /// continuation keys, `model` mismatches, or extensions attempt to overwrite reserved keys.
    pub fn to_anthropic_messages_body(
        &self,
        model: &str,
        options: &ProviderRequestOptions,
    ) -> Result<Value, ContextV2Error> {
        validate_provider_request_options(options)?;
        self.verify_target_dialect_and_opaque_blocks(
            "Anthropic Messages",
            is_anthropic_messages_dialect,
        )?;
        if self.manifest.model_id != model {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!(
                    "manifest model '{}' does not match target model '{model}'",
                    self.manifest.model_id
                ),
            });
        }
        let (system_prompt, messages) = format_anthropic_items(&self.items);
        let mut body = Map::new();
        body.insert("model".to_owned(), Value::String(model.to_owned()));
        if !system_prompt.is_empty() {
            body.insert("system".to_owned(), Value::String(system_prompt));
        }
        body.insert("messages".to_owned(), Value::Array(messages));
        body.insert(
            "stream".to_owned(),
            Value::Bool(options.stream.unwrap_or(true)),
        );
        body.insert(
            "max_tokens".to_owned(),
            json!(options.max_output_tokens.unwrap_or(256)),
        );
        merge_safe_extensions(
            &mut body,
            &options.provider_extensions,
            &["model", "system", "messages", "stream", "max_tokens"],
        )?;
        let result = Value::Object(body);
        reject_remote_continuation_in_json(&result, "anthropic_messages.body")?;
        Ok(result)
    }
}

fn item_role(trust: SegmentTrust) -> &'static str {
    match trust {
        SegmentTrust::Provider => "assistant",
        SegmentTrust::Control
        | SegmentTrust::User
        | SegmentTrust::Repository
        | SegmentTrust::Document
        | SegmentTrust::Tool => "user",
    }
}

fn format_openai_items(items: &[SerializedContextItem]) -> (String, Vec<Value>) {
    let mut instructions = Vec::new();
    let mut input_items = Vec::new();
    for item in items {
        match &item.payload {
            SerializedSegmentPayload::Utf8 { text } => {
                if matches!(
                    item.kind,
                    SegmentKind::Instruction | SegmentKind::Role | SegmentKind::Skill
                ) {
                    instructions.push(text.clone());
                } else {
                    input_items.push(json!({
                        "type": "message",
                        "role": item_role(item.trust),
                        "content": [{"type": "input_text", "text": text}],
                    }));
                }
            }
            SerializedSegmentPayload::ProviderOpaqueBytes { opaque_hex, .. } => {
                input_items.push(json!({
                    "type": "reasoning",
                    "id": item.id,
                    "encrypted_content": opaque_hex,
                }));
            }
        }
    }
    (instructions.join("\n\n"), input_items)
}

fn format_anthropic_items(items: &[SerializedContextItem]) -> (String, Vec<Value>) {
    let mut system_parts = Vec::new();
    let mut messages = Vec::new();
    for item in items {
        match &item.payload {
            SerializedSegmentPayload::Utf8 { text } => {
                if matches!(
                    item.kind,
                    SegmentKind::Instruction | SegmentKind::Role | SegmentKind::Skill
                ) {
                    system_parts.push(text.clone());
                } else {
                    messages.push(json!({
                        "role": item_role(item.trust),
                        "content": [{"type": "text", "text": text}],
                    }));
                }
            }
            SerializedSegmentPayload::ProviderOpaqueBytes { opaque_hex, .. } => {
                messages.push(json!({
                    "role": "assistant",
                    "content": [{"type": "redacted_thinking", "data": opaque_hex}],
                }));
            }
        }
    }
    (system_parts.join("\n\n"), messages)
}

pub(crate) fn merge_safe_extensions(
    body: &mut Map<String, Value>,
    extensions: &BTreeMap<String, Value>,
    reserved: &[&str],
) -> Result<(), ContextV2Error> {
    for (key, value) in extensions {
        if reserved.contains(&key.as_str()) {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("provider extension cannot overwrite reserved key '{key}'"),
            });
        }
        body.insert(key.clone(), value.clone());
    }
    Ok(())
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

pub(super) fn is_forbidden_continuation_key(key: &str) -> bool {
    let normalized = normalize_key(key);
    matches!(
        normalized.as_str(),
        "previousresponseid"
            | "conversation"
            | "conversationid"
            | "threadid"
            | "sessionid"
            | "previousconversationid"
            | "previousmessageid"
            | "continuation"
            | "continuationid"
            | "continuationtoken"
            | "contextcontinuation"
            | "remotecontextid"
            | "remotesessionid"
            | "assistantthreadid"
            | "chatsessionid"
            | "serverthreadid"
            | "serverhistoryid"
            | "responsesconversation"
    )
}

fn depth_limit_err(path: &str) -> ContextV2Error {
    ContextV2Error::InvalidManifest {
        reason: format!("JSON nesting exceeds max depth ({MAX_JSON_INSPECTION_DEPTH}) at '{path}'"),
    }
}

fn node_limit_err() -> ContextV2Error {
    ContextV2Error::InvalidManifest {
        reason: format!("JSON extension node count exceeds {MAX_INSPECTED_JSON_NODES}"),
    }
}

/// Recursively scan a JSON value (to bounded depth `MAX_JSON_INSPECTION_DEPTH`) and reject
/// any forbidden remote continuation key (`previous_response_id`, `conversation`,
/// `conversation_id`, `thread_id`, `session_id`, and equivalents).
///
/// Enforces node count and depth bounds before allocating child path strings or pushing onto
/// the traversal stack.
///
/// # Errors
/// Returns [`ContextV2Error::RemoteContextReferenceForbidden`] when a forbidden key is
/// present, or [`ContextV2Error::InvalidManifest`] when nesting or node bounds are exceeded.
pub fn reject_remote_continuation_in_json(
    value: &Value,
    root_path: &str,
) -> Result<(), ContextV2Error> {
    let mut stack: Vec<(&Value, String, usize)> = vec![(value, root_path.to_owned(), 0)];
    let mut queued = 1_usize;
    while let Some((current, path, depth)) = stack.pop() {
        if depth > MAX_JSON_INSPECTION_DEPTH {
            return Err(depth_limit_err(&path));
        }
        let next_depth = depth.saturating_add(1);
        match current {
            Value::Object(map) => {
                for (key, child) in map {
                    if is_forbidden_continuation_key(key) {
                        return Err(ContextV2Error::RemoteContextReferenceForbidden {
                            field_path: format!("{path}.{key}"),
                            key: key.clone(),
                        });
                    }
                    queued = queued.saturating_add(1);
                    if queued > MAX_INSPECTED_JSON_NODES {
                        return Err(node_limit_err());
                    }
                    if next_depth > MAX_JSON_INSPECTION_DEPTH {
                        return Err(depth_limit_err(&path));
                    }
                    stack.push((child, format!("{path}.{key}"), next_depth));
                }
            }
            Value::Array(items) => {
                for (idx, child) in items.iter().enumerate() {
                    queued = queued.saturating_add(1);
                    if queued > MAX_INSPECTED_JSON_NODES {
                        return Err(node_limit_err());
                    }
                    if next_depth > MAX_JSON_INSPECTION_DEPTH {
                        return Err(depth_limit_err(&path));
                    }
                    stack.push((child, format!("{path}[{idx}]"), next_depth));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    Ok(())
}

/// Validate request options and nested `provider_extensions` against forbidden remote
/// continuation references before any network or broker dispatch.
///
/// # Errors
/// Returns [`ContextV2Error::RemoteContextReferenceForbidden`] when any continuation field
/// appears in normal options or nested extensions, or [`ContextV2Error::InvalidManifest`] when
/// extension count/key/depth bounds are exceeded.
pub fn validate_provider_request_options(
    options: &ProviderRequestOptions,
) -> Result<(), ContextV2Error> {
    for (present, field_name) in [
        (
            options.previous_response_id.is_some(),
            "previous_response_id",
        ),
        (options.conversation.is_some(), "conversation"),
        (options.conversation_id.is_some(), "conversation_id"),
        (options.thread_id.is_some(), "thread_id"),
        (options.session_id.is_some(), "session_id"),
    ] {
        if present {
            return Err(ContextV2Error::RemoteContextReferenceForbidden {
                field_path: format!("options.{field_name}"),
                key: field_name.to_owned(),
            });
        }
    }
    if options.provider_extensions.len() > MAX_PROVIDER_EXTENSIONS {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!(
                "provider_extensions exceeds maximum entry count ({MAX_PROVIDER_EXTENSIONS})"
            ),
        });
    }
    for (key, value) in &options.provider_extensions {
        if !is_valid_bounded_text(key, 256) {
            return Err(ContextV2Error::InvalidManifest {
                reason: "provider extension key must be non-blank bounded text".to_owned(),
            });
        }
        let path = format!("options.provider_extensions.{key}");
        if is_forbidden_continuation_key(key) {
            return Err(ContextV2Error::RemoteContextReferenceForbidden {
                field_path: path,
                key: key.clone(),
            });
        }
        reject_remote_continuation_in_json(value, &path)?;
    }
    Ok(())
}

/// Validate a Context v2 manifest, enforce lineage, data policies, declassification and
/// `provider_opaque` guarantees, and deterministically serialize the explicit payload.
///
/// # Errors
/// Returns [`ContextV2Error`] on any pre-network violation (remote continuation, v1/mode
/// violation, incomplete lineage, missing bytes, policy conflict, or compaction invalidation).
pub fn validate_and_serialize_context_v2(
    manifest: &ContextManifest,
    target: &ContextValidationTarget,
    options: &ProviderRequestOptions,
    env: &ContextResolutionEnv,
    local_correlation: Option<RemoteCorrelationMetadata>,
) -> Result<ValidatedExplicitContext, ContextV2Error> {
    validate_provider_request_options(options)?;
    manifest.validate_structure()?;
    detect_external_lineage_cycles(&manifest.segments, &env.external_lineage)?;

    let excluded_sources = collect_excluded_sources(&manifest.segments);
    let mut items = Vec::new();
    let mut exclusions = Vec::new();

    for seg in &manifest.segments {
        match seg.selection {
            SegmentSelection::Excluded => {
                let reason = seg
                    .reason
                    .clone()
                    .ok_or_else(|| ContextV2Error::InvalidManifest {
                        reason: format!("excluded segment '{}' missing reason", seg.id),
                    })?;
                exclusions.push(ExcludedSegmentRecord {
                    id: seg.id.clone(),
                    kind: seg.kind,
                    source_ref: seg.source_ref.clone(),
                    reason,
                    effective_data_policy_ref: seg.effective_data_policy_ref.clone(),
                });
            }
            SegmentSelection::Accessible => {}
            SegmentSelection::Included => {
                if seg.kind == SegmentKind::ProviderOpaque {
                    validate_included_opaque_block(seg, manifest, target, env, &excluded_sources)?;
                }
                validate_included_segment_policy(seg, manifest, target, env)?;
                let item = serialize_included_segment(seg, env)?;
                items.push(item);
            }
        }
    }

    if manifest.provider_profile_ref != target.provider_profile_ref {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "manifest provider profile '{}' does not match target '{}'",
                manifest.provider_profile_ref, target.provider_profile_ref
            ),
        });
    }

    let explicit_payload_json = json!({
        "schema_version": CONTEXT_SCHEMA_VERSION_V2,
        "context_mode": CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY,
        "provider_profile_ref": manifest.provider_profile_ref,
        "model_id": manifest.model_id,
        "items": items,
        "exclusions": exclusions,
    });
    reject_remote_continuation_in_json(&explicit_payload_json, "explicit_payload")?;
    let payload_digest = canonical_sha256(&explicit_payload_json)
        .map_err(|err| ContextV2Error::CanonicalDigest(err.to_string()))?;
    if env.verification_mode == VerificationMode::Strict && payload_digest != manifest.payload_hash
    {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "manifest payload_hash {} diverges from serialized payload {}",
                manifest.payload_hash, payload_digest
            ),
        });
    }
    let manifest_digest = canonical_sha256(manifest)
        .map_err(|err| ContextV2Error::CanonicalDigest(err.to_string()))?;

    Ok(ValidatedExplicitContext {
        manifest: manifest.clone(),
        manifest_digest,
        target_locality: target.target_locality,
        target_provider_profile_ref: target.provider_profile_ref.clone(),
        target_dialect_ref: target.dialect_ref.clone(),
        items,
        exclusions,
        payload_digest,
        explicit_payload_json,
        local_correlation,
    })
}

pub(super) struct ExcludedSources {
    pub(super) excluded_only: BTreeSet<(String, Option<String>)>,
    pub(super) unavailable: BTreeSet<(String, Option<String>)>,
}

fn insert_source_keys(set: &mut BTreeSet<(String, Option<String>)>, seg: &ContextSegment) {
    set.insert((seg.source_ref.clone(), seg.source_revision.clone()));
    set.insert((seg.source_ref.clone(), None));
}

pub(super) fn collect_excluded_sources(segments: &[ContextSegment]) -> ExcludedSources {
    let mut excluded_only = BTreeSet::new();
    let mut unavailable = BTreeSet::new();
    for seg in segments {
        if matches!(
            seg.availability,
            SegmentAvailability::Purged | SegmentAvailability::Missing
        ) {
            insert_source_keys(&mut unavailable, seg);
        } else if matches!(
            seg.selection,
            SegmentSelection::Excluded | SegmentSelection::Accessible
        ) {
            insert_source_keys(&mut excluded_only, seg);
        }
    }
    ExcludedSources {
        excluded_only,
        unavailable,
    }
}

pub(super) fn validate_included_opaque_block(
    seg: &ContextSegment,
    manifest: &ContextManifest,
    target: &ContextValidationTarget,
    env: &ContextResolutionEnv,
    excluded_sources: &ExcludedSources,
) -> Result<(), ContextV2Error> {
    let Some(meta) = &seg.opaque_metadata else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "provider_opaque segment '{}' missing opaque_metadata",
                seg.id
            ),
        });
    };
    if meta.provider_profile_ref != target.provider_profile_ref
        || meta.dialect_ref != target.dialect_ref
    {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "provider_opaque segment '{}' is bound to ({}, {}), cannot emit to ({}, {})",
                seg.id,
                meta.provider_profile_ref,
                meta.dialect_ref,
                target.provider_profile_ref,
                target.dialect_ref
            ),
        });
    }
    if env.verification_mode != VerificationMode::SyntheticFixture {
        let qual_key = (
            meta.protocol_qualification_ref.id.clone(),
            meta.protocol_qualification_ref.version,
        );
        let Some(known_proto) = env.qualified_opaque_protocols.get(&qual_key) else {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "unqualified protocol reference '{}' v{} for opaque segment '{}'",
                    qual_key.0, qual_key.1, seg.id
                ),
            });
        };
        if known_proto != &meta.protocol_qualification_ref {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "opaque protocol qualification digest mismatch on '{}'",
                    seg.id
                ),
            });
        }
    }
    check_opaque_ancestors_and_deps(seg, meta, manifest, env, excluded_sources)
}

fn check_opaque_ancestors_and_deps(
    seg: &ContextSegment,
    meta: &super::schema::OpaqueMetadata,
    manifest: &ContextManifest,
    env: &ContextResolutionEnv,
    excluded_sources: &ExcludedSources,
) -> Result<(), ContextV2Error> {
    let transitive = collect_transitive_sources(seg, &manifest.segments, &env.external_lineage)?;
    for anc in &transitive {
        let key_exact = (anc.source_ref.clone(), anc.source_revision.clone());
        let key_any = (anc.source_ref.clone(), None);
        if excluded_sources.unavailable.contains(&key_exact)
            || excluded_sources.unavailable.contains(&key_any)
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "provider_opaque segment '{}' depends on unavailable source '{}'",
                    seg.id, anc.source_ref
                ),
            });
        }
        if let Some(rev) = &anc.source_revision
            && env
                .purged_or_revoked_sources
                .contains(&(anc.source_ref.clone(), rev.clone()))
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "provider_opaque segment '{}' depends on purged or revoked source '{}@{}'",
                    seg.id, anc.source_ref, rev
                ),
            });
        }
    }
    let unsummarized =
        collect_unsummarized_sources(seg, &manifest.segments, &env.external_lineage)?;
    for anc in &unsummarized {
        let key_exact = (anc.source_ref.clone(), anc.source_revision.clone());
        let key_any = (anc.source_ref.clone(), None);
        if excluded_sources.excluded_only.contains(&key_exact)
            || excluded_sources.excluded_only.contains(&key_any)
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "provider_opaque segment '{}' depends on non-included antecedent '{}'",
                    seg.id, anc.source_ref
                ),
            });
        }
    }
    check_opaque_dependency_manifests(seg, meta, env)
}

fn check_opaque_dependency_manifests(
    seg: &ContextSegment,
    meta: &super::schema::OpaqueMetadata,
    env: &ContextResolutionEnv,
) -> Result<(), ContextV2Error> {
    for dep in &meta.dependency_manifest_refs {
        let Some(state) = env.known_manifests.get(&dep.manifest_id) else {
            if env.verification_mode != VerificationMode::SyntheticFixture {
                return Err(ContextV2Error::ContextLineageIncomplete {
                    reason: format!(
                        "dependency manifest {} missing for opaque segment '{}'",
                        dep.manifest_id, seg.id
                    ),
                });
            }
            continue;
        };
        if state.original_digest != dep.digest
            || state.current_reserialized_digest != dep.digest
            || state.compacted_or_reserialized
            || state.has_excluded_or_purged_dependency
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "dependency manifest {} invalidated by compaction or exclusion for '{}'",
                    dep.manifest_id, seg.id
                ),
            });
        }
    }
    Ok(())
}

fn lookup_valid_policy<'a>(
    pol_ref: &PolicyRef,
    env: &'a ContextResolutionEnv,
    context_label: &str,
) -> Result<&'a ContextDataPolicy, ContextV2Error> {
    let key = (pol_ref.id.clone(), pol_ref.version);
    let Some(policy) = env.policies.get(&key) else {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "unknown data policy '{}' v{} on {context_label}",
                pol_ref.id, pol_ref.version
            ),
        });
    };
    if policy.policy_ref.digest != pol_ref.digest {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "data policy digest mismatch for '{}' v{} on {context_label}",
                pol_ref.id, pol_ref.version
            ),
        });
    }
    if policy.revoked {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "data policy '{}' v{} is revoked on {context_label}",
                pol_ref.id, pol_ref.version
            ),
        });
    }
    policy.local_retention.validate("local_copy")?;
    policy.provider_retention.validate("provider_copy")?;
    Ok(policy)
}

#[derive(Clone)]
struct IntersectedConstraints {
    locality: DataLocality,
    allowed_destinations: AllowedDestinations,
    acl_principals: Option<BTreeSet<String>>,
    local_retention: RetentionWindow,
    provider_retention: RetentionWindow,
    before_policy_refs: Vec<PolicyRef>,
}

fn intersect_destinations(
    left: &AllowedDestinations,
    right: &AllowedDestinations,
) -> AllowedDestinations {
    match (left, right) {
        (AllowedDestinations::LocalOnly, _) | (_, AllowedDestinations::LocalOnly) => {
            AllowedDestinations::LocalOnly
        }
        (AllowedDestinations::AnyApprovedRemote, other)
        | (other, AllowedDestinations::AnyApprovedRemote) => other.clone(),
        (
            AllowedDestinations::Specific {
                destinations: first,
            },
            AllowedDestinations::Specific {
                destinations: second,
            },
        ) => AllowedDestinations::Specific {
            destinations: first.intersection(second).cloned().collect(),
        },
    }
}

fn check_segment_not_purged_or_revoked(
    seg: &ContextSegment,
    env: &ContextResolutionEnv,
) -> Result<(), ContextV2Error> {
    if let Some(rev) = &seg.source_revision {
        let key = (seg.source_ref.clone(), rev.clone());
        if env.purged_or_revoked_sources.contains(&key) {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "included segment '{}' refers to purged or revoked source '{}@{}'",
                    seg.id, seg.source_ref, rev
                ),
            });
        }
        if env
            .segment_contents
            .get(&key)
            .is_some_and(|stored| stored.purged || stored.revoked)
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "stored content for segment '{}' was purged or revoked",
                    seg.id
                ),
            });
        }
    }
    if let Some(meta) = &seg.opaque_metadata
        && env
            .opaque_contents
            .get(&meta.content_ref)
            .is_some_and(|stored| stored.purged || stored.revoked)
    {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "opaque content for segment '{}' was purged or revoked",
                seg.id
            ),
        });
    }
    Ok(())
}

pub(super) fn validate_included_segment_policy(
    seg: &ContextSegment,
    manifest: &ContextManifest,
    target: &ContextValidationTarget,
    env: &ContextResolutionEnv,
) -> Result<(), ContextV2Error> {
    check_segment_not_purged_or_revoked(seg, env)?;
    let Some(seg_pol_ref) = &seg.effective_data_policy_ref else {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "included segment '{}' missing effective_data_policy_ref",
                seg.id
            ),
        });
    };
    let seg_policy = lookup_valid_policy(seg_pol_ref, env, &seg.id)?;
    let ancestors = collect_transitive_sources(seg, &manifest.segments, &env.external_lineage)?;
    let anc_constraints = intersect_ancestor_policies(seg, &ancestors, env)?;

    let effective_provider_retention = if let Some(decl_ref) = &seg.declassification_ref {
        verify_declassification(
            seg,
            decl_ref,
            seg_pol_ref,
            anc_constraints.as_ref(),
            target,
            env,
        )?;
        seg_policy.provider_retention
    } else if let Some(constraints) = &anc_constraints {
        verify_policy_does_not_weaken(seg, seg_policy, constraints)?;
        seg_policy
            .provider_retention
            .intersect(constraints.provider_retention, "provider_copy")?
    } else {
        seg_policy.provider_retention
    };
    verify_policy_against_target(seg, seg_policy, effective_provider_retention, target)
}

fn intersect_ancestor_policies(
    seg: &ContextSegment,
    ancestors: &[LineageSource],
    env: &ContextResolutionEnv,
) -> Result<Option<IntersectedConstraints>, ContextV2Error> {
    if ancestors.is_empty() {
        return Ok(None);
    }
    let mut locality = DataLocality::ApprovedRemote;
    let mut allowed = AllowedDestinations::AnyApprovedRemote;
    let mut acl: Option<BTreeSet<String>> = None;
    let mut local_ret = RetentionWindow::default();
    let mut provider_ret = RetentionWindow::default();
    let mut before_refs = Vec::new();

    for anc in ancestors {
        if let Some(rev) = &anc.source_revision
            && env
                .purged_or_revoked_sources
                .contains(&(anc.source_ref.clone(), rev.clone()))
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "segment '{}' inherits from purged or revoked source '{}@{}'",
                    seg.id, anc.source_ref, rev
                ),
            });
        }
        let Some(anc_pol_ref) = &anc.data_policy_ref else {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "ancestor '{}' of '{}' is missing data_policy_ref",
                    anc.source_ref, seg.id
                ),
            });
        };
        let anc_policy = lookup_valid_policy(anc_pol_ref, env, &anc.source_ref)?;
        before_refs.push(anc_pol_ref.clone());
        if anc_policy.locality == DataLocality::LocalOnly {
            locality = DataLocality::LocalOnly;
        }
        allowed = intersect_destinations(&allowed, &anc_policy.allowed_destinations);
        if !anc_policy.acl_principals.is_empty() {
            acl = Some(match acl {
                None => anc_policy.acl_principals.clone(),
                Some(current) => current
                    .intersection(&anc_policy.acl_principals)
                    .cloned()
                    .collect(),
            });
        }
        local_ret = local_ret.intersect(anc_policy.local_retention, "local_copy")?;
        provider_ret = provider_ret.intersect(anc_policy.provider_retention, "provider_copy")?;
    }
    if matches!(&acl, Some(set) if set.is_empty()) {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!("disjoint ACL principals among ancestors of '{}'", seg.id),
        });
    }
    Ok(Some(IntersectedConstraints {
        locality,
        allowed_destinations: allowed,
        acl_principals: acl,
        local_retention: local_ret,
        provider_retention: provider_ret,
        before_policy_refs: before_refs,
    }))
}

fn verify_policy_does_not_weaken(
    seg: &ContextSegment,
    seg_policy: &ContextDataPolicy,
    anc: &IntersectedConstraints,
) -> Result<(), ContextV2Error> {
    if anc.locality == DataLocality::LocalOnly && seg_policy.locality != DataLocality::LocalOnly {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "segment '{}' cannot relax inherited local_only policy without declassification",
                seg.id
            ),
        });
    }
    match (&anc.allowed_destinations, &seg_policy.allowed_destinations) {
        (
            AllowedDestinations::LocalOnly | AllowedDestinations::Specific { .. },
            AllowedDestinations::LocalOnly,
        )
        | (AllowedDestinations::AnyApprovedRemote, _) => {}
        (AllowedDestinations::LocalOnly, _) => {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!("segment '{}' widens destination beyond local_only", seg.id),
            });
        }
        (
            AllowedDestinations::Specific { destinations: base },
            AllowedDestinations::Specific {
                destinations: derived,
            },
        ) => {
            if !derived.is_subset(base) {
                return Err(ContextV2Error::DataPolicyConflict {
                    reason: format!("segment '{}' widens allowed destinations", seg.id),
                });
            }
        }
        (AllowedDestinations::Specific { .. }, AllowedDestinations::AnyApprovedRemote) => {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "segment '{}' widens specific destinations to AnyApprovedRemote",
                    seg.id
                ),
            });
        }
    }
    if let Some(base_acl) = &anc.acl_principals
        && (seg_policy.acl_principals.is_empty() || !seg_policy.acl_principals.is_subset(base_acl))
    {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!("segment '{}' widens inherited ACL principals", seg.id),
        });
    }
    seg_policy
        .local_retention
        .is_no_weaker_than(anc.local_retention, "local_copy")?;
    seg_policy
        .provider_retention
        .is_no_weaker_than(anc.provider_retention, "provider_copy")?;
    Ok(())
}

fn verify_declassification(
    seg: &ContextSegment,
    decl_ref: &PolicyRef,
    seg_pol_ref: &PolicyRef,
    anc_constraints: Option<&IntersectedConstraints>,
    target: &ContextValidationTarget,
    env: &ContextResolutionEnv,
) -> Result<(), ContextV2Error> {
    let key = (decl_ref.id.clone(), decl_ref.version);
    let Some(decision) = env.declassifications.get(&key) else {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "unknown declassification decision '{}' v{} on '{}'",
                decl_ref.id, decl_ref.version, seg.id
            ),
        });
    };
    if decision.decision_ref.digest != decl_ref.digest {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!("declassification digest mismatch on '{}'", seg.id),
        });
    }
    if !decision.authorized_by_human {
        return Err(ContextV2Error::DeclassificationAuthorityRequired {
            reason: format!(
                "declassification '{}' lacks authorized human principal",
                decl_ref.id
            ),
        });
    }
    if decision.revoked || target.now_ms > decision.valid_until_ms {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!("declassification '{}' is revoked or expired", decl_ref.id),
        });
    }
    if seg.content_hash != Some(decision.target_content_digest) {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!("declassification content digest mismatch on '{}'", seg.id),
        });
    }
    if &decision.after_policy_ref != seg_pol_ref {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!("declassification after_policy_ref mismatch on '{}'", seg.id),
        });
    }
    if !decision
        .allowed_destinations
        .contains(&target.destination_id)
    {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "target destination '{}' outside declassification scope",
                target.destination_id
            ),
        });
    }
    if let Some(constraints) = anc_constraints {
        for before in &constraints.before_policy_refs {
            if !decision.before_policy_refs.contains(before) {
                return Err(ContextV2Error::DataPolicyConflict {
                    reason: format!(
                        "declassification '{}' omits ancestor policy '{}'",
                        decl_ref.id, before.id
                    ),
                });
            }
        }
    }
    Ok(())
}

fn verify_policy_against_target(
    seg: &ContextSegment,
    policy: &ContextDataPolicy,
    effective_provider_retention: RetentionWindow,
    target: &ContextValidationTarget,
) -> Result<(), ContextV2Error> {
    if policy.locality == DataLocality::LocalOnly
        && target.target_locality != DataLocality::LocalOnly
    {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "segment '{}' has local_only policy and cannot be sent to approved_remote target",
                seg.id
            ),
        });
    }
    match &policy.allowed_destinations {
        AllowedDestinations::LocalOnly if target.target_locality != DataLocality::LocalOnly => {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!("segment '{}' restricts destination to local_only", seg.id),
            });
        }
        AllowedDestinations::Specific { destinations }
            if !destinations.contains(&target.destination_id) =>
        {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "destination '{}' is not allowed by policy '{}' on segment '{}'",
                    target.destination_id, policy.policy_ref.id, seg.id
                ),
            });
        }
        AllowedDestinations::LocalOnly
        | AllowedDestinations::Specific { .. }
        | AllowedDestinations::AnyApprovedRemote => {}
    }
    if !policy.acl_principals.is_empty() {
        let authorized = target
            .principal_id
            .as_ref()
            .is_some_and(|principal| policy.acl_principals.contains(principal));
        if !authorized {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!("principal lacks ACL access for segment '{}'", seg.id),
            });
        }
    }
    if let Some(observed_ms) = target.provider_retention_ms {
        effective_provider_retention.check_duration(observed_ms, "provider_copy")?;
    } else if target.target_locality == DataLocality::ApprovedRemote
        && let Some(max_ms) = effective_provider_retention.max_retention_ms
    {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "unknown remote retention while '{}' caps provider copy at {max_ms}ms",
                seg.id
            ),
        });
    }
    Ok(())
}

fn serialize_included_segment(
    seg: &ContextSegment,
    env: &ContextResolutionEnv,
) -> Result<SerializedContextItem, ContextV2Error> {
    let Some(expected_hash) = seg.content_hash else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("included segment '{}' missing content_hash", seg.id),
        });
    };
    let Some(rev) = &seg.source_revision else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("included segment '{}' missing source_revision", seg.id),
        });
    };
    let Some(expected_size) = seg.size_bytes else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("included segment '{}' missing size_bytes", seg.id),
        });
    };
    let payload = if seg.kind == SegmentKind::ProviderOpaque {
        serialize_included_opaque_payload(seg, expected_hash, expected_size, env)?
    } else {
        serialize_included_portable_payload(seg, rev, expected_hash, expected_size, env)?
    };
    Ok(SerializedContextItem {
        id: seg.id.clone(),
        kind: seg.kind,
        trust: seg.trust,
        source_ref: seg.source_ref.clone(),
        source_revision: rev.clone(),
        content_hash: expected_hash,
        payload,
    })
}

fn serialize_included_opaque_payload(
    seg: &ContextSegment,
    expected_hash: Sha256Digest,
    expected_size: u64,
    env: &ContextResolutionEnv,
) -> Result<SerializedSegmentPayload, ContextV2Error> {
    let Some(meta) = &seg.opaque_metadata else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("provider_opaque segment '{}' missing metadata", seg.id),
        });
    };
    let stored = env.opaque_contents.get(&meta.content_ref).ok_or_else(|| {
        ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "opaque bytes unavailable for content_ref '{}'",
                meta.content_ref
            ),
        }
    })?;
    verify_stored_bytes(stored, expected_hash, expected_size, &seg.id)?;
    Ok(SerializedSegmentPayload::ProviderOpaqueBytes {
        provider_profile_ref: meta.provider_profile_ref.clone(),
        dialect_ref: meta.dialect_ref.clone(),
        content_ref: meta.content_ref.clone(),
        protocol_purpose: meta.protocol_purpose.clone(),
        opaque_hex: encode_lower_hex(&stored.bytes),
    })
}

fn serialize_included_portable_payload(
    seg: &ContextSegment,
    rev: &str,
    expected_hash: Sha256Digest,
    expected_size: u64,
    env: &ContextResolutionEnv,
) -> Result<SerializedSegmentPayload, ContextV2Error> {
    let key = (seg.source_ref.clone(), rev.to_owned());
    if let Some(stored) = env.segment_contents.get(&key) {
        verify_stored_bytes(stored, expected_hash, expected_size, &seg.id)?;
        let text = String::from_utf8(stored.bytes.clone()).map_err(|_| {
            ContextV2Error::ContextLineageIncomplete {
                reason: format!("segment '{}' bytes are not valid UTF-8", seg.id),
            }
        })?;
        return Ok(SerializedSegmentPayload::Utf8 { text });
    }
    if env.verification_mode == VerificationMode::SyntheticFixture {
        return Ok(SerializedSegmentPayload::Utf8 {
            text: format!("[synthetic:{}:{expected_hash}]", seg.id),
        });
    }
    Err(ContextV2Error::ContextLineageIncomplete {
        reason: format!(
            "available content bytes missing for segment '{}' ({}@{})",
            seg.id, seg.source_ref, rev
        ),
    })
}

fn verify_stored_bytes(
    stored: &StoredContent,
    expected_hash: Sha256Digest,
    expected_size: u64,
    seg_id: &str,
) -> Result<(), ContextV2Error> {
    if stored.purged || stored.revoked {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("content for segment '{seg_id}' was purged or revoked"),
        });
    }
    let actual_size = u64::try_from(stored.bytes.len()).map_err(|_| {
        ContextV2Error::ContextLineageIncomplete {
            reason: format!("segment '{seg_id}' size exceeds u64"),
        }
    })?;
    if actual_size != expected_size {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "segment '{seg_id}' size {actual_size} does not match manifest {expected_size}"
            ),
        });
    }
    let actual_hash = Sha256Digest::from_bytes(&stored.bytes);
    if actual_hash != expected_hash {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "segment '{seg_id}' SHA-256 {actual_hash} does not match manifest {expected_hash}"
            ),
        });
    }
    Ok(())
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        if let Some(&hi) = HEX.get(usize::from(byte >> 4)) {
            out.push(char::from(hi));
        }
        if let Some(&lo) = HEX.get(usize::from(byte & 0x0f)) {
            out.push(char::from(lo));
        }
    }
    out
}

fn build_segment_lookup_map(
    all_segments: &[ContextSegment],
) -> Result<BTreeMap<(String, String), &ContextSegment>, ContextV2Error> {
    let mut by_key = BTreeMap::new();
    for item in all_segments {
        if let Some(rev) = &item.source_revision
            && by_key
                .insert((item.source_ref.clone(), rev.clone()), item)
                .is_some()
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "duplicate segment source revision '{}@{}' in manifest",
                    item.source_ref, rev
                ),
            });
        }
    }
    Ok(by_key)
}

fn verify_parent_segment_consistency(
    current: &LineageSource,
    parent_seg: &ContextSegment,
    rev: &str,
) -> Result<(), ContextV2Error> {
    if parent_seg.lineage.status != ContextLineageStatus::Complete {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "parent segment '{}' ({}@{}) has incomplete lineage",
                parent_seg.id, current.source_ref, rev
            ),
        });
    }
    if current.data_policy_ref != parent_seg.effective_data_policy_ref {
        return Err(ContextV2Error::DataPolicyConflict {
            reason: format!(
                "source_ref '{}@{}' policy diverges from parent segment '{}'",
                current.source_ref, rev, parent_seg.id
            ),
        });
    }
    if current.content_hash != parent_seg.content_hash {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "source_ref '{}@{}' content_hash diverges from parent segment '{}'",
                current.source_ref, rev, parent_seg.id
            ),
        });
    }
    Ok(())
}

fn enqueue_lineage_source(
    src: &LineageSource,
    next_depth: usize,
    visited: &mut BTreeSet<(String, Option<String>)>,
    queue: &mut VecDeque<(LineageSource, usize)>,
) -> Result<(), ContextV2Error> {
    if next_depth > MAX_LINEAGE_DEPTH {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("lineage closure depth exceeds limit ({MAX_LINEAGE_DEPTH})"),
        });
    }
    let key = (src.source_ref.clone(), src.source_revision.clone());
    if visited.insert(key) {
        queue.push_back((src.clone(), next_depth));
    }
    Ok(())
}

fn collect_lineage_sources_with_mode(
    seg: &ContextSegment,
    all_segments: &[ContextSegment],
    external_lineage: &BTreeMap<(String, String), Vec<LineageSource>>,
    stop_behind_included_summary: bool,
) -> Result<Vec<LineageSource>, ContextV2Error> {
    let by_key = build_segment_lookup_map(all_segments)?;
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    for src in &seg.lineage.source_refs {
        enqueue_lineage_source(src, 1, &mut visited, &mut queue)?;
    }
    let mut collected = Vec::new();
    while let Some((current, depth)) = queue.pop_front() {
        let next_depth = depth.saturating_add(1);
        if let Some(rev) = &current.source_revision {
            let node_key = (current.source_ref.clone(), rev.clone());
            let mut expand_external = true;
            if let Some(parent_seg) = by_key.get(&node_key) {
                verify_parent_segment_consistency(&current, parent_seg, rev)?;
                let is_included_summary = parent_seg.kind == SegmentKind::Summary
                    && parent_seg.selection == SegmentSelection::Included;
                if stop_behind_included_summary && is_included_summary {
                    expand_external = false;
                } else {
                    for next in &parent_seg.lineage.source_refs {
                        enqueue_lineage_source(next, next_depth, &mut visited, &mut queue)?;
                    }
                }
            }
            if expand_external && let Some(ext_sources) = external_lineage.get(&node_key) {
                for next in ext_sources {
                    enqueue_lineage_source(next, next_depth, &mut visited, &mut queue)?;
                }
            }
        }
        collected.push(current);
    }
    Ok(collected)
}

fn collect_transitive_sources(
    seg: &ContextSegment,
    all_segments: &[ContextSegment],
    external_lineage: &BTreeMap<(String, String), Vec<LineageSource>>,
) -> Result<Vec<LineageSource>, ContextV2Error> {
    collect_lineage_sources_with_mode(seg, all_segments, external_lineage, false)
}

fn collect_unsummarized_sources(
    seg: &ContextSegment,
    all_segments: &[ContextSegment],
    external_lineage: &BTreeMap<(String, String), Vec<LineageSource>>,
) -> Result<Vec<LineageSource>, ContextV2Error> {
    collect_lineage_sources_with_mode(seg, all_segments, external_lineage, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtVisit {
    Visiting,
    Visited,
}

fn detect_external_lineage_cycles(
    segments: &[ContextSegment],
    external_lineage: &BTreeMap<(String, String), Vec<LineageSource>>,
) -> Result<(), ContextV2Error> {
    if external_lineage.is_empty() {
        return Ok(());
    }
    let mut adjacency: BTreeMap<(String, String), Vec<(String, String)>> = BTreeMap::new();
    for seg in segments {
        if let Some(rev) = &seg.source_revision {
            let node = (seg.source_ref.clone(), rev.clone());
            let entry = adjacency.entry(node).or_default();
            for src in &seg.lineage.source_refs {
                if let Some(src_rev) = &src.source_revision {
                    entry.push((src.source_ref.clone(), src_rev.clone()));
                }
            }
        }
    }
    for (node, sources) in external_lineage {
        let entry = adjacency.entry(node.clone()).or_default();
        for src in sources {
            if let Some(src_rev) = &src.source_revision {
                entry.push((src.source_ref.clone(), src_rev.clone()));
            }
        }
    }
    let mut state = BTreeMap::new();
    let keys: Vec<(String, String)> = adjacency.keys().cloned().collect();
    for node in keys {
        if !state.contains_key(&node) {
            dfs_external(&node, &adjacency, &mut state, 0)?;
        }
    }
    Ok(())
}

fn dfs_external(
    node: &(String, String),
    adjacency: &BTreeMap<(String, String), Vec<(String, String)>>,
    state: &mut BTreeMap<(String, String), ExtVisit>,
    depth: usize,
) -> Result<(), ContextV2Error> {
    if depth > MAX_LINEAGE_DEPTH {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("external lineage depth exceeds limit ({MAX_LINEAGE_DEPTH})"),
        });
    }
    state.insert(node.clone(), ExtVisit::Visiting);
    if let Some(neighbors) = adjacency.get(node) {
        for next in neighbors {
            match state.get(next) {
                Some(ExtVisit::Visiting) => {
                    return Err(ContextV2Error::ContextLineageIncomplete {
                        reason: format!(
                            "cycle detected in lineage closure at '{}@{}'",
                            next.0, next.1
                        ),
                    });
                }
                Some(ExtVisit::Visited) => {}
                None => dfs_external(next, adjacency, state, depth.saturating_add(1))?,
            }
        }
    }
    state.insert(node.clone(), ExtVisit::Visited);
    Ok(())
}
