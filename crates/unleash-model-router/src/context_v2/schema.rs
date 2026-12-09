// SPDX-License-Identifier: Apache-2.0
//! Closed DTOs and structural validation for `ContextManifest` (`unleash.context.v2`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use unleash_domain::{
    ActionId, AgentId, InvocationId, ManifestId, ModelCallId, SessionId, Sha256Digest,
};
use unleash_protocol::parse_json_value_strict;

use super::{ContextV2Error, MAX_LINEAGE_DEPTH, MAX_MANIFEST_SEGMENTS};

/// Canonical schema version for Context v2 manifests (`REQ-MODEL-010`).
pub const CONTEXT_SCHEMA_VERSION_V2: &str = "unleash.context.v2";

/// Only valid V1 context mode (`REQ-MODEL-010`).
pub const CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY: &str = "explicit_unleash_history";

const MAX_MANIFEST_JSON_BYTES: usize = 8_388_608;
const MAX_REF_BYTES: usize = 4_096;
const MAX_REASON_BYTES: usize = 16_384;

fn parse_prefixed_sha256_str<E: serde::de::Error>(raw: &str) -> Result<Sha256Digest, E> {
    let Some(hex) = raw.strip_prefix("sha256:") else {
        return Err(E::custom("expected sha256:<64 lowercase hex>"));
    };
    Sha256Digest::parse_hex(hex).map_err(E::custom)
}

pub(super) fn deserialize_prefixed_sha256<'de, D>(de: D) -> Result<Sha256Digest, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(de)?;
    parse_prefixed_sha256_str(&raw)
}

pub(super) fn deserialize_opt_sha256<'de, D>(de: D) -> Result<Option<Sha256Digest>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(de)?;
    raw.as_deref().map(parse_prefixed_sha256_str).transpose()
}

pub(super) fn is_valid_bounded_text(value: &str, max_len: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_len && !value.chars().any(char::is_control)
}

fn check_text_field(value: &str, max_len: usize, field: &str) -> Result<(), ContextV2Error> {
    if !is_valid_bounded_text(value, max_len) {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!("field '{field}' must be non-blank bounded text without control chars"),
        });
    }
    Ok(())
}

/// Immutable versioned policy or qualification reference (`{ id, version, digest }`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyRef {
    /// Policy identifier.
    pub id: String,
    /// Positive version number (`>= 1`).
    pub version: u64,
    /// Canonical SHA-256 digest of the immutable policy document.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub digest: Sha256Digest,
}

impl PolicyRef {
    pub(super) fn validate_shape(&self, field: &str) -> Result<(), ContextV2Error> {
        check_text_field(&self.id, MAX_REF_BYTES, field)?;
        if self.version == 0 {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("policy reference '{field}' version must be >= 1"),
            });
        }
        Ok(())
    }
}

/// Closed kind of context segment in `unleash.context.v2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    /// System/harness control instruction.
    Instruction,
    /// Role definition.
    Role,
    /// Skill definition or instructions.
    Skill,
    /// Explicit conversation message.
    Message,
    /// Selected document content.
    Document,
    /// Selected code snippet or artifact.
    Code,
    /// Tool execution observation.
    ToolResult,
    /// Compaction summary derived from prior segments.
    Summary,
    /// Qualified provider-native encrypted/opaque block.
    ProviderOpaque,
}

/// Closed selection status of a context segment in the prepared manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentSelection {
    /// Accessible to the agent, not selected for this payload.
    Accessible,
    /// Explicitly included in the prepared outgoing payload.
    Included,
    /// Explicitly excluded with a recorded reason.
    Excluded,
}

/// Closed trust origin of a segment (`trust` does not replace `effective_data_policy_ref`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentTrust {
    /// Harness/system control plane.
    Control,
    /// Authenticated human user input.
    User,
    /// Repository content.
    Repository,
    /// External/indexed document content.
    Document,
    /// Tool execution output.
    Tool,
    /// Model/provider output.
    Provider,
}

/// Closed storage availability state of a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentAvailability {
    /// Full bytes retained in Unleash storage.
    Retained,
    /// Redacted copy retained in Unleash storage.
    Redacted,
    /// Purged from storage; metadata/tombstone only.
    Purged,
    /// Encrypted/opaque bytes retained for a qualified provider dialect.
    Opaque,
    /// Missing or lost bytes.
    Missing,
}

/// Lineage kind distinguishing direct sources from derived artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageKind {
    /// Direct un-derived source (`source_refs` empty, `producer_action_ref` null).
    Source,
    /// Derived artifact (`source_refs` non-empty and `producer_action_ref` present when complete).
    Derived,
}

/// Completeness status of segment lineage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextLineageStatus {
    /// Full lineage, revisions, hashes, and policies are known.
    Complete,
    /// Lineage is incomplete or unknown; segment cannot be included.
    Unknown,
}

/// One antecedent source referenced in `SegmentLineage`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineageSource {
    /// Source object reference.
    pub source_ref: String,
    /// Source revision (required when lineage status is `complete`).
    pub source_revision: Option<String>,
    /// SHA-256 content hash (required when lineage status is `complete`).
    #[serde(deserialize_with = "deserialize_opt_sha256")]
    pub content_hash: Option<Sha256Digest>,
    /// Effective data policy of this source (required when lineage status is `complete`).
    pub data_policy_ref: Option<PolicyRef>,
}

/// Provenance and completeness metadata attached to every `ContextSegment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentLineage {
    /// Direct source or derived artifact.
    pub kind: LineageKind,
    /// Completeness status.
    pub status: ContextLineageStatus,
    /// Ordered unique antecedent sources.
    pub source_refs: Vec<LineageSource>,
    /// Producer broker action UUID (null for `source`, required UUID for complete `derived`).
    pub producer_action_ref: Option<ActionId>,
}

/// Exact `(manifest_id, digest)` dependency pinned by a `provider_opaque` segment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyManifestRef {
    /// Dependent manifest UUID.
    pub manifest_id: ManifestId,
    /// Immutable digest of that manifest.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub digest: Sha256Digest,
}

/// Closed metadata required on every `provider_opaque` segment and forbidden on all other kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpaqueMetadata {
    /// Exact provider profile that produced this opaque block.
    pub provider_profile_ref: String,
    /// Exact qualified dialect reference that produced this opaque block.
    pub dialect_ref: String,
    /// Model call UUID that originally produced this opaque block.
    pub origin_model_call_id: ModelCallId,
    /// Content store reference for the encrypted/opaque byte payload.
    pub content_ref: String,
    /// Protocol purpose justifying explicit retention and re-emission.
    pub protocol_purpose: String,
    /// Qualification proof reference for this opaque protocol mechanism.
    pub protocol_qualification_ref: PolicyRef,
    /// Exact dependency manifests whose serialized prefixes bind this block.
    pub dependency_manifest_refs: Vec<DependencyManifestRef>,
}

/// One segment in an immutable `ContextManifest` (`unleash.context.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSegment {
    /// Unique segment identifier within this manifest.
    pub id: String,
    /// Closed segment kind.
    pub kind: SegmentKind,
    /// Source reference identifier.
    pub source_ref: String,
    /// Exact source revision (required when `selection == included`).
    pub source_revision: Option<String>,
    /// SHA-256 digest of segment bytes (required when `selection == included`).
    #[serde(deserialize_with = "deserialize_opt_sha256")]
    pub content_hash: Option<Sha256Digest>,
    /// Selection decision (`accessible`, `included`, or `excluded`).
    pub selection: SegmentSelection,
    /// Trust origin.
    pub trust: SegmentTrust,
    /// Storage availability.
    pub availability: SegmentAvailability,
    /// Exclusion reason (required when `selection == excluded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Effective data policy (required when `selection == included`).
    pub effective_data_policy_ref: Option<PolicyRef>,
    /// Segment lineage and provenance.
    pub lineage: SegmentLineage,
    /// Byte length of prepared segment when known (required when `selection == included`).
    pub size_bytes: Option<u64>,
    /// Optional explicit human declassification decision reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declassification_ref: Option<PolicyRef>,
    /// Opaque block metadata (required for `provider_opaque`, forbidden otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_metadata: Option<OpaqueMetadata>,
}

/// Closed immutable `ContextManifest` (`unleash.context.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextManifest {
    /// Must equal `"unleash.context.v2"`.
    pub schema_version: String,
    /// Unique manifest UUID.
    pub manifest_id: ManifestId,
    /// Owning invocation UUID.
    pub invocation_id: InvocationId,
    /// Owning Unleash durable session UUID.
    pub session_id: SessionId,
    /// Owning logical agent UUID.
    pub agent_id: AgentId,
    /// Role binding reference.
    pub role_binding_ref: String,
    /// Optional workflow run reference.
    pub workflow_run_ref: Option<String>,
    /// Selected model profile reference.
    pub model_profile_ref: String,
    /// Scope revision at manifest construction.
    pub scope_revision: u64,
    /// Non-empty causal trigger references.
    pub trigger_refs: Vec<String>,
    /// Ordered segments (`included`, `excluded`, and `accessible`).
    pub segments: Vec<ContextSegment>,
    /// Canonical SHA-256 digest of the prepared payload.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub payload_hash: Sha256Digest,
    /// Effective retention policy reference.
    pub retention_policy_ref: String,
    /// Target model call UUID.
    pub model_call_id: ModelCallId,
    /// Target broker action UUID.
    pub action_id: ActionId,
    /// Immutable invocation bundle digest.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub invocation_bundle_digest: Sha256Digest,
    /// Optional parent manifest UUID.
    pub parent_manifest_id: Option<ManifestId>,
    /// Provider profile reference.
    pub provider_profile_ref: String,
    /// Target model identifier.
    pub model_id: String,
    /// Capability snapshot reference.
    pub capability_snapshot_ref: String,
    /// Must equal `"explicit_unleash_history"`.
    pub context_mode: String,
}

impl ContextManifest {
    /// Strictly parse and structurally validate a `ContextManifest` JSON string.
    ///
    /// Rejects duplicate JSON keys at every depth, unknown fields, non-v2 versions
    /// (no v1 conversion per ADR-23), non-explicit `context_mode`, incomplete lineage
    /// constraints, and intra-manifest cycles.
    ///
    /// # Errors
    /// Returns [`ContextV2Error`] if JSON parsing, schema rules, or lineage checks fail.
    pub fn from_json_str(raw: &str) -> Result<Self, ContextV2Error> {
        if raw.len() > MAX_MANIFEST_JSON_BYTES {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("context manifest exceeds {MAX_MANIFEST_JSON_BYTES} bytes"),
            });
        }
        let value =
            parse_json_value_strict(raw).map_err(|err| ContextV2Error::InvalidManifest {
                reason: err.to_string(),
            })?;
        Self::from_json_value(&value)
    }

    /// Strictly parse and structurally validate a `ContextManifest` from a JSON [`Value`].
    ///
    /// # Errors
    /// Returns [`ContextV2Error`] if schema version, `context_mode`, closed schema rules,
    /// or structural lineage invariants fail.
    pub fn from_json_value(value: &Value) -> Result<Self, ContextV2Error> {
        let Some(root) = value.as_object() else {
            return Err(ContextV2Error::InvalidManifest {
                reason: "context manifest root must be a JSON object".to_owned(),
            });
        };
        check_root_version_and_mode(root)?;
        check_raw_segments_and_uuids(root)?;
        let manifest: Self = serde_json::from_value(value.clone()).map_err(|err| {
            ContextV2Error::InvalidManifest {
                reason: err.to_string(),
            }
        })?;
        manifest.validate_structure()?;
        Ok(manifest)
    }

    /// Validate closed structural and intra-manifest lineage invariants without external I/O.
    ///
    /// # Errors
    /// Returns [`ContextV2Error`] when version, `context_mode`, required fields, lineage
    /// rules, `opaque_metadata` constraints, or lineage acyclicity fail.
    pub fn validate_structure(&self) -> Result<(), ContextV2Error> {
        if self.schema_version != CONTEXT_SCHEMA_VERSION_V2 {
            return Err(ContextV2Error::UnsupportedSchemaVersion {
                found: self.schema_version.clone(),
            });
        }
        if self.context_mode != CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY {
            return Err(ContextV2Error::UnsupportedContextMode {
                mode: self.context_mode.clone(),
            });
        }
        self.validate_top_level_fields()?;
        self.validate_all_segments()?;
        detect_intra_manifest_cycles(&self.segments)?;
        Ok(())
    }

    fn validate_top_level_fields(&self) -> Result<(), ContextV2Error> {
        for (is_nil, name) in [
            (self.manifest_id.as_uuid().is_nil(), "manifest_id"),
            (self.invocation_id.as_uuid().is_nil(), "invocation_id"),
            (self.session_id.as_uuid().is_nil(), "session_id"),
            (self.agent_id.as_uuid().is_nil(), "agent_id"),
            (self.model_call_id.as_uuid().is_nil(), "model_call_id"),
            (self.action_id.as_uuid().is_nil(), "action_id"),
        ] {
            if is_nil {
                return Err(ContextV2Error::InvalidManifest {
                    reason: format!("field '{name}' must not be nil UUID"),
                });
            }
        }
        if let Some(parent) = self.parent_manifest_id {
            if parent.as_uuid().is_nil() {
                return Err(ContextV2Error::InvalidManifest {
                    reason: "parent_manifest_id must not be nil UUID".to_owned(),
                });
            }
            if parent == self.manifest_id {
                return Err(ContextV2Error::ContextLineageIncomplete {
                    reason: "parent_manifest_id cannot reference manifest_id itself".to_owned(),
                });
            }
        }
        for (text, field) in [
            (&self.role_binding_ref, "role_binding_ref"),
            (&self.model_profile_ref, "model_profile_ref"),
            (&self.retention_policy_ref, "retention_policy_ref"),
            (&self.provider_profile_ref, "provider_profile_ref"),
            (&self.model_id, "model_id"),
            (&self.capability_snapshot_ref, "capability_snapshot_ref"),
        ] {
            check_text_field(text, MAX_REF_BYTES, field)?;
        }
        if let Some(run_ref) = &self.workflow_run_ref {
            check_text_field(run_ref, MAX_REF_BYTES, "workflow_run_ref")?;
        }
        if self.trigger_refs.is_empty() {
            return Err(ContextV2Error::InvalidManifest {
                reason: "trigger_refs must contain at least one entry".to_owned(),
            });
        }
        for trigger in &self.trigger_refs {
            check_text_field(trigger, MAX_REF_BYTES, "trigger_refs[]")?;
        }
        if self.segments.len() > MAX_MANIFEST_SEGMENTS {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("segment count exceeds limit ({MAX_MANIFEST_SEGMENTS})"),
            });
        }
        Ok(())
    }

    fn validate_all_segments(&self) -> Result<(), ContextV2Error> {
        let mut seen_ids = BTreeSet::new();
        for seg in &self.segments {
            if !seen_ids.insert(seg.id.as_str()) {
                return Err(ContextV2Error::InvalidManifest {
                    reason: format!("duplicate segment id '{}'", seg.id),
                });
            }
            validate_segment_structure(seg, self)?;
        }
        Ok(())
    }
}

fn check_root_version_and_mode(
    root: &serde_json::Map<String, Value>,
) -> Result<(), ContextV2Error> {
    match root.get("schema_version") {
        Some(Value::String(ver)) if ver == CONTEXT_SCHEMA_VERSION_V2 => {}
        Some(Value::String(ver)) => {
            return Err(ContextV2Error::UnsupportedSchemaVersion { found: ver.clone() });
        }
        Some(other) => {
            return Err(ContextV2Error::UnsupportedSchemaVersion {
                found: other.to_string(),
            });
        }
        None => {
            return Err(ContextV2Error::UnsupportedSchemaVersion {
                found: "<missing>".to_owned(),
            });
        }
    }
    for key in [
        "previous_response_id",
        "conversation",
        "conversation_id",
        "thread_id",
    ] {
        if root.contains_key(key) {
            return Err(ContextV2Error::RemoteContextReferenceForbidden {
                field_path: format!("manifest.{key}"),
                key: key.to_owned(),
            });
        }
    }
    match root.get("context_mode") {
        Some(Value::String(mode)) if mode == CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY => Ok(()),
        Some(Value::String(mode)) => {
            Err(ContextV2Error::UnsupportedContextMode { mode: mode.clone() })
        }
        Some(other) => Err(ContextV2Error::UnsupportedContextMode {
            mode: other.to_string(),
        }),
        None => Err(ContextV2Error::UnsupportedContextMode {
            mode: "<missing>".to_owned(),
        }),
    }
}

fn check_raw_uuid_format(val: Option<&Value>, field: &str) -> Result<(), ContextV2Error> {
    let Some(val) = val else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    let Some(s) = val.as_str() else {
        return Ok(());
    };
    let bytes = s.as_bytes();
    let valid_len_and_hyphens = bytes.len() == 36
        && bytes.get(8) == Some(&b'-')
        && bytes.get(13) == Some(&b'-')
        && bytes.get(18) == Some(&b'-')
        && bytes.get(23) == Some(&b'-');
    let valid_chars = bytes.iter().enumerate().all(|(idx, &byte)| match idx {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
    });
    if !valid_len_and_hyphens || !valid_chars {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!("field '{field}' must be a canonical lowercase UUID"),
        });
    }
    Ok(())
}

fn check_raw_segments_and_uuids(
    root: &serde_json::Map<String, Value>,
) -> Result<(), ContextV2Error> {
    if let Some(Value::Array(triggers)) = root.get("trigger_refs")
        && triggers.len() > MAX_MANIFEST_SEGMENTS
    {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!("trigger_refs count exceeds limit ({MAX_MANIFEST_SEGMENTS})"),
        });
    }
    for field in [
        "manifest_id",
        "invocation_id",
        "session_id",
        "agent_id",
        "model_call_id",
        "action_id",
        "parent_manifest_id",
    ] {
        check_raw_uuid_format(root.get(field), field)?;
    }
    let Some(Value::Array(segments)) = root.get("segments") else {
        return Ok(());
    };
    if segments.len() > MAX_MANIFEST_SEGMENTS {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!("segment count exceeds limit ({MAX_MANIFEST_SEGMENTS})"),
        });
    }
    for seg in segments {
        let Some(obj) = seg.as_object() else {
            continue;
        };
        if obj.get("kind").and_then(Value::as_str) != Some("provider_opaque")
            && obj.contains_key("opaque_metadata")
        {
            return Err(ContextV2Error::InvalidManifest {
                reason: "opaque_metadata is forbidden when segment kind is not 'provider_opaque'"
                    .to_owned(),
            });
        }
        if let Some(lineage) = obj.get("lineage").and_then(Value::as_object) {
            check_raw_uuid_format(
                lineage.get("producer_action_ref"),
                "segments[].lineage.producer_action_ref",
            )?;
        }
        if let Some(opaque) = obj.get("opaque_metadata").and_then(Value::as_object) {
            check_raw_uuid_format(
                opaque.get("origin_model_call_id"),
                "segments[].opaque_metadata.origin_model_call_id",
            )?;
            if let Some(Value::Array(deps)) = opaque.get("dependency_manifest_refs") {
                for dep in deps {
                    check_raw_uuid_format(
                        dep.get("manifest_id"),
                        "segments[].opaque_metadata.dependency_manifest_refs[].manifest_id",
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn validate_segment_structure(
    seg: &ContextSegment,
    manifest: &ContextManifest,
) -> Result<(), ContextV2Error> {
    check_text_field(&seg.id, MAX_REF_BYTES, "segments[].id")?;
    check_text_field(&seg.source_ref, MAX_REF_BYTES, "segments[].source_ref")?;
    if let Some(rev) = &seg.source_revision {
        check_text_field(rev, MAX_REF_BYTES, "segments[].source_revision")?;
    }
    if let Some(pol) = &seg.effective_data_policy_ref {
        pol.validate_shape("segments[].effective_data_policy_ref")?;
    }
    if let Some(decl) = &seg.declassification_ref {
        decl.validate_shape("segments[].declassification_ref")?;
    }
    validate_segment_selection_rules(seg)?;
    validate_segment_kind_and_opaque(seg, manifest)?;
    validate_segment_lineage(seg)?;
    Ok(())
}

fn validate_segment_selection_rules(seg: &ContextSegment) -> Result<(), ContextV2Error> {
    if seg.selection == SegmentSelection::Included {
        if seg.content_hash.is_none() || seg.size_bytes.is_none() || seg.source_revision.is_none() {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "included segment '{}' must carry content_hash, source_revision and size_bytes",
                    seg.id
                ),
            });
        }
        if seg.effective_data_policy_ref.is_none() {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "included segment '{}' must carry effective_data_policy_ref",
                    seg.id
                ),
            });
        }
        if seg.lineage.status != ContextLineageStatus::Complete {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!("included segment '{}' must have complete lineage", seg.id),
            });
        }
        if matches!(
            seg.availability,
            SegmentAvailability::Purged | SegmentAvailability::Missing
        ) {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "included segment '{}' has unavailable storage state {:?}",
                    seg.id, seg.availability
                ),
            });
        }
        if seg.kind == SegmentKind::ProviderOpaque
            && seg.availability != SegmentAvailability::Opaque
        {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "included provider_opaque segment '{}' must have availability='opaque'",
                    seg.id
                ),
            });
        }
    }
    if seg.selection == SegmentSelection::Excluded {
        let Some(reason) = &seg.reason else {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!(
                    "excluded segment '{}' must provide a non-empty reason",
                    seg.id
                ),
            });
        };
        check_text_field(reason, MAX_REASON_BYTES, "segments[].reason")?;
    }
    Ok(())
}

fn validate_segment_kind_and_opaque(
    seg: &ContextSegment,
    manifest: &ContextManifest,
) -> Result<(), ContextV2Error> {
    if matches!(seg.kind, SegmentKind::Summary | SegmentKind::ProviderOpaque)
        && seg.lineage.kind != LineageKind::Derived
    {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "segment '{}' of kind {:?} must have derived lineage",
                seg.id, seg.kind
            ),
        });
    }
    if seg.kind == SegmentKind::ProviderOpaque {
        let Some(meta) = &seg.opaque_metadata else {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "provider_opaque segment '{}' is missing opaque_metadata",
                    seg.id
                ),
            });
        };
        validate_opaque_metadata(meta, &seg.id, manifest)?;
    } else if seg.opaque_metadata.is_some() {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!(
                "non-opaque segment '{}' cannot carry opaque_metadata",
                seg.id
            ),
        });
    }
    Ok(())
}

fn validate_opaque_metadata(
    meta: &OpaqueMetadata,
    seg_id: &str,
    manifest: &ContextManifest,
) -> Result<(), ContextV2Error> {
    check_text_field(
        &meta.provider_profile_ref,
        MAX_REF_BYTES,
        "opaque_metadata.provider_profile_ref",
    )?;
    check_text_field(
        &meta.dialect_ref,
        MAX_REF_BYTES,
        "opaque_metadata.dialect_ref",
    )?;
    check_text_field(
        &meta.content_ref,
        MAX_REF_BYTES,
        "opaque_metadata.content_ref",
    )?;
    check_text_field(
        &meta.protocol_purpose,
        MAX_REF_BYTES,
        "opaque_metadata.protocol_purpose",
    )?;
    meta.protocol_qualification_ref
        .validate_shape("opaque_metadata.protocol_qualification_ref")?;
    if meta.origin_model_call_id.as_uuid().is_nil()
        || meta.origin_model_call_id == manifest.model_call_id
    {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "opaque_metadata.origin_model_call_id on '{seg_id}' is invalid or self-referential"
            ),
        });
    }
    if meta.dependency_manifest_refs.is_empty() {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!(
                "opaque_metadata on '{seg_id}' must reference at least one dependency manifest"
            ),
        });
    }
    let mut seen_deps = BTreeSet::new();
    for dep in &meta.dependency_manifest_refs {
        if dep.manifest_id.as_uuid().is_nil() {
            return Err(ContextV2Error::InvalidManifest {
                reason: "dependency_manifest_refs contains nil UUID".to_owned(),
            });
        }
        if dep.manifest_id == manifest.manifest_id {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!("opaque segment '{seg_id}' creates a dependency self-cycle"),
            });
        }
        if !seen_deps.insert(dep) {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("duplicate dependency_manifest_refs entry on '{seg_id}'"),
            });
        }
    }
    Ok(())
}

fn validate_segment_lineage(seg: &ContextSegment) -> Result<(), ContextV2Error> {
    let mut seen_sources = BTreeSet::new();
    for src in &seg.lineage.source_refs {
        check_text_field(
            &src.source_ref,
            MAX_REF_BYTES,
            "lineage.source_refs[].source_ref",
        )?;
        if let Some(rev) = &src.source_revision {
            check_text_field(rev, MAX_REF_BYTES, "lineage.source_refs[].source_revision")?;
        }
        if let Some(pol) = &src.data_policy_ref {
            pol.validate_shape("lineage.source_refs[].data_policy_ref")?;
        }
        if !seen_sources.insert(src) {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!(
                    "duplicate lineage source_refs entry on segment '{}'",
                    seg.id
                ),
            });
        }
    }
    match seg.lineage.kind {
        LineageKind::Source => {
            if !seg.lineage.source_refs.is_empty() || seg.lineage.producer_action_ref.is_some() {
                return Err(ContextV2Error::ContextLineageIncomplete {
                    reason: format!(
                        "source segment '{}' cannot carry source_refs or producer_action_ref",
                        seg.id
                    ),
                });
            }
        }
        LineageKind::Derived => {
            if seg.lineage.status == ContextLineageStatus::Complete {
                if seg.lineage.source_refs.is_empty() {
                    return Err(ContextV2Error::ContextLineageIncomplete {
                        reason: format!(
                            "complete derived segment '{}' must have at least one source_ref",
                            seg.id
                        ),
                    });
                }
                let Some(producer) = seg.lineage.producer_action_ref else {
                    return Err(ContextV2Error::ContextLineageIncomplete {
                        reason: format!(
                            "complete derived segment '{}' must carry producer_action_ref",
                            seg.id
                        ),
                    });
                };
                if producer.as_uuid().is_nil() {
                    return Err(ContextV2Error::InvalidManifest {
                        reason: format!("producer_action_ref on '{}' must not be nil UUID", seg.id),
                    });
                }
            }
        }
    }
    if seg.lineage.status == ContextLineageStatus::Complete {
        for src in &seg.lineage.source_refs {
            if src.source_revision.is_none() || src.content_hash.is_none() {
                return Err(ContextV2Error::ContextLineageIncomplete {
                    reason: format!(
                        "complete lineage on '{}' needs source_revision and content_hash for '{}'",
                        seg.id, src.source_ref
                    ),
                });
            }
            if src.data_policy_ref.is_none() {
                return Err(ContextV2Error::DataPolicyConflict {
                    reason: format!(
                        "complete lineage on '{}' requires data_policy_ref for '{}'",
                        seg.id, src.source_ref
                    ),
                });
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitColor {
    Visiting,
    Visited,
}

type SourceNode = (String, String);

fn detect_intra_manifest_cycles(segments: &[ContextSegment]) -> Result<(), ContextV2Error> {
    let mut adjacency: BTreeMap<SourceNode, Vec<SourceNode>> = BTreeMap::new();
    for seg in segments {
        if let Some(rev) = &seg.source_revision {
            let node = (seg.source_ref.clone(), rev.clone());
            let entry = adjacency.entry(node.clone()).or_default();
            for src in &seg.lineage.source_refs {
                if let Some(src_rev) = &src.source_revision {
                    let target = (src.source_ref.clone(), src_rev.clone());
                    if target == node {
                        return Err(ContextV2Error::ContextLineageIncomplete {
                            reason: format!(
                                "self-referential lineage cycle on '{}@{}'",
                                node.0, node.1
                            ),
                        });
                    }
                    entry.push(target);
                } else if src.source_ref == seg.source_ref {
                    return Err(ContextV2Error::ContextLineageIncomplete {
                        reason: format!("self-referential lineage cycle on '{}'", seg.source_ref),
                    });
                }
            }
        }
    }
    let mut colors: BTreeMap<SourceNode, VisitColor> = BTreeMap::new();
    let keys: Vec<SourceNode> = adjacency.keys().cloned().collect();
    for node in keys {
        if !colors.contains_key(&node) {
            dfs_check_cycle(&node, &adjacency, &mut colors, 0)?;
        }
    }
    Ok(())
}

fn dfs_check_cycle(
    node: &SourceNode,
    adjacency: &BTreeMap<SourceNode, Vec<SourceNode>>,
    colors: &mut BTreeMap<SourceNode, VisitColor>,
    depth: usize,
) -> Result<(), ContextV2Error> {
    if depth > MAX_LINEAGE_DEPTH {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("lineage graph depth exceeds limit ({MAX_LINEAGE_DEPTH})"),
        });
    }
    colors.insert(node.clone(), VisitColor::Visiting);
    if let Some(neighbors) = adjacency.get(node) {
        for next in neighbors {
            match colors.get(next) {
                Some(VisitColor::Visiting) => {
                    return Err(ContextV2Error::ContextLineageIncomplete {
                        reason: format!(
                            "cycle detected in context lineage involving '{}@{}'",
                            next.0, next.1
                        ),
                    });
                }
                Some(VisitColor::Visited) => {}
                None => dfs_check_cycle(next, adjacency, colors, depth.saturating_add(1))?,
            }
        }
    }
    colors.insert(node.clone(), VisitColor::Visited);
    Ok(())
}
