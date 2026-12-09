// SPDX-License-Identifier: Apache-2.0
//! Explicit Context v2 reconstruction from durable Unleash session history.
//!
//! Handles crash recovery (ignoring stale remote correlation IDs), provider/dialect
//! changes (dropping non-portable `provider_opaque` blocks), and Unleash compaction
//! re-serialization changes (dropping all subsequent `provider_opaque` blocks).

use std::collections::{BTreeMap, BTreeSet};

use unleash_domain::{
    ActionId, AgentId, InvocationId, ManifestId, ModelCallId, SessionId, Sha256Digest,
};

use super::schema::{
    CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY, CONTEXT_SCHEMA_VERSION_V2, ContextLineageStatus,
    ContextManifest, ContextSegment, LineageKind, OpaqueMetadata, PolicyRef, SegmentAvailability,
    SegmentKind, SegmentLineage, SegmentSelection, SegmentTrust,
};
use super::validate::{
    ContextResolutionEnv, ContextValidationTarget, ProviderRequestOptions,
    RemoteCorrelationMetadata, ValidatedExplicitContext, VerificationMode,
    collect_excluded_sources, validate_and_serialize_context_v2, validate_included_opaque_block,
    validate_included_segment_policy, validate_provider_request_options,
};
use super::{ContextV2Error, MAX_MANIFEST_SEGMENTS};

/// One durable history entry stored by Unleash to reconstruct explicit Context v2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableHistoryItem {
    /// Monotonic turn index in the durable Unleash session history.
    pub turn_index: u64,
    /// Stable segment identifier.
    pub id: String,
    /// Closed segment kind.
    pub kind: SegmentKind,
    /// Source reference identifier.
    pub source_ref: String,
    /// Exact source revision.
    pub source_revision: Option<String>,
    /// Trust origin.
    pub trust: SegmentTrust,
    /// Storage availability state.
    pub availability: SegmentAvailability,
    /// Effective data policy reference.
    pub effective_data_policy_ref: Option<PolicyRef>,
    /// Segment provenance and lineage.
    pub lineage: SegmentLineage,
    /// Stored bytes (`None` if purged or lost).
    pub content_bytes: Option<Vec<u8>>,
    /// Recorded SHA-256 content hash when persisted.
    pub expected_content_hash: Option<Sha256Digest>,
    /// Optional explicit human declassification reference.
    pub declassification_ref: Option<PolicyRef>,
    /// Opaque metadata (present iff `kind == SegmentKind::ProviderOpaque`).
    pub opaque_metadata: Option<OpaqueMetadata>,
    /// True if missing/unavailable bytes must block continuation with `ContextLineageIncomplete`.
    pub essential: bool,
    /// True if an earlier turn compaction or re-serialization modified this block's prefix.
    pub invalidated_by_compaction_reserialization: bool,
    /// Optional explicit exclusion reason already attached to this history entry.
    pub pre_excluded_reason: Option<String>,
}

/// Inputs required to reconstruct an explicit Context v2 manifest after crash, compaction,
/// or provider change.
#[derive(Debug, Clone)]
pub struct ExplicitContextBuildInput<'a> {
    /// Manifest UUID allocated for this call.
    pub manifest_id: ManifestId,
    /// Owning invocation UUID.
    pub invocation_id: InvocationId,
    /// Owning Unleash durable session UUID.
    pub session_id: SessionId,
    /// Owning logical agent UUID.
    pub agent_id: AgentId,
    /// Role binding reference.
    pub role_binding_ref: &'a str,
    /// Optional workflow run reference.
    pub workflow_run_ref: Option<&'a str>,
    /// Selected model profile reference.
    pub model_profile_ref: &'a str,
    /// Scope revision.
    pub scope_revision: u64,
    /// Non-empty causal trigger references.
    pub trigger_refs: &'a [String],
    /// Effective retention policy reference.
    pub retention_policy_ref: &'a str,
    /// Target model call UUID.
    pub model_call_id: ModelCallId,
    /// Target broker action UUID.
    pub action_id: ActionId,
    /// Immutable invocation bundle digest.
    pub invocation_bundle_digest: Sha256Digest,
    /// Optional parent manifest UUID.
    pub parent_manifest_id: Option<ManifestId>,
    /// Capability snapshot reference.
    pub capability_snapshot_ref: &'a str,
    /// Durable Unleash history entries in session memory.
    pub history_items: &'a [DurableHistoryItem],
    /// Local correlation metadata (stale remote IDs permitted here, never transmitted).
    pub local_correlation: Option<RemoteCorrelationMetadata>,
    /// Target call parameters and locality constraints.
    pub target: &'a ContextValidationTarget,
    /// Provider request options and nested extensions (checked for continuation fields).
    pub options: &'a ProviderRequestOptions,
    /// Earliest turn index affected by Unleash compaction/reserialization, if any.
    pub compacted_at_or_before_turn: Option<u64>,
}

/// Reconstruct an explicit `unleash.context.v2` context from durable Unleash history.
///
/// - Accepts stale remote IDs strictly inside `local_correlation` (never emitted).
/// - Rejects any continuation reference in `options` or nested extensions pre-network.
/// - Drops `provider_opaque` blocks bound to another provider/dialect, lost bytes,
///   excluded/purged antecedents, or turns subsequent to a compaction/reserialization change.
/// - Fails explicitly with [`ContextV2Error::ContextLineageIncomplete`] when an essential
///   segment is missing or unrecoverable, without fabricating missing text or reasoning.
///
/// # Errors
/// Returns [`ContextV2Error`] if options violate anti-continuation rules, an essential
/// segment is missing/corrupt/out-of-policy, or no valid context segments remain.
pub fn reconstruct_explicit_context(
    input: &ExplicitContextBuildInput<'_>,
    env: &ContextResolutionEnv,
) -> Result<ValidatedExplicitContext, ContextV2Error> {
    validate_provider_request_options(input.options)?;
    if input.history_items.len() > MAX_MANIFEST_SEGMENTS {
        return Err(ContextV2Error::InvalidManifest {
            reason: format!("history item count exceeds {MAX_MANIFEST_SEGMENTS}"),
        });
    }

    let mut ordered: Vec<(usize, &DurableHistoryItem)> =
        input.history_items.iter().enumerate().collect();
    ordered.sort_by_key(|(pos, item)| (item.turn_index, *pos));

    let mut local_env = env.clone();
    if local_env.verification_mode == VerificationMode::Strict {
        local_env.verification_mode = VerificationMode::StrictAllowingSyntheticPayloadHash;
    }

    let mut item_by_id: BTreeMap<&str, &DurableHistoryItem> = BTreeMap::new();
    let mut excluded_sources: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    let mut segments = Vec::with_capacity(ordered.len());

    for (_, item) in ordered {
        if item_by_id.insert(item.id.as_str(), item).is_some() {
            return Err(ContextV2Error::InvalidManifest {
                reason: format!("duplicate history item id '{}'", item.id),
            });
        }
        let seg = build_segment_from_item(item, input, &mut local_env, &mut excluded_sources)?;
        segments.push(seg);
    }

    prune_invalidated_segments_fixpoint(input, &local_env, &item_by_id, &mut segments)?;

    if !segments
        .iter()
        .any(|seg| seg.selection == SegmentSelection::Included)
    {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: "no authorized context segments remain after explicit reconstruction"
                .to_owned(),
        });
    }

    let mut manifest = assemble_manifest(input, segments);
    let preliminary = validate_and_serialize_context_v2(
        &manifest,
        input.target,
        input.options,
        &local_env,
        input.local_correlation.clone(),
    )?;
    manifest.payload_hash = preliminary.payload_digest;
    if env.verification_mode != VerificationMode::SyntheticFixture {
        local_env.verification_mode = VerificationMode::Strict;
    }
    validate_and_serialize_context_v2(
        &manifest,
        input.target,
        input.options,
        &local_env,
        input.local_correlation.clone(),
    )
}

fn prune_invalidated_segments_fixpoint(
    input: &ExplicitContextBuildInput<'_>,
    local_env: &ContextResolutionEnv,
    item_by_id: &BTreeMap<&str, &DurableHistoryItem>,
    segments: &mut [ContextSegment],
) -> Result<(), ContextV2Error> {
    let max_passes = segments.len().saturating_add(1);
    for _ in 0..max_passes {
        let mut changed = false;
        let excluded_sources = collect_excluded_sources(segments);
        let snapshot = assemble_manifest(input, segments.to_vec());
        for idx in 0..segments.len() {
            let Some(seg) = segments.get(idx) else {
                continue;
            };
            if seg.selection != SegmentSelection::Included {
                continue;
            }
            let essential = item_by_id
                .get(seg.id.as_str())
                .is_some_and(|it| it.essential);
            let check = if seg.kind == SegmentKind::ProviderOpaque {
                validate_included_opaque_block(
                    seg,
                    &snapshot,
                    input.target,
                    local_env,
                    &excluded_sources,
                )
            } else {
                Ok(())
            }
            .and_then(|()| {
                validate_included_segment_policy(seg, &snapshot, input.target, local_env)
            });
            if let Err(err) = check {
                if essential {
                    return Err(err);
                }
                if let Some(slot) = segments.get_mut(idx) {
                    slot.selection = SegmentSelection::Excluded;
                    slot.reason = Some(if slot.kind == SegmentKind::ProviderOpaque {
                        "compaction_reserialization_or_antecedent_changed".to_owned()
                    } else {
                        "excluded_by_antecedent_or_policy".to_owned()
                    });
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    Ok(())
}

fn is_item_purged_or_revoked(item: &DurableHistoryItem, env: &ContextResolutionEnv) -> bool {
    if matches!(
        item.availability,
        SegmentAvailability::Purged | SegmentAvailability::Missing
    ) {
        return true;
    }
    if let Some(rev) = &item.source_revision {
        let key = (item.source_ref.clone(), rev.clone());
        if env.purged_or_revoked_sources.contains(&key)
            || env
                .segment_contents
                .get(&key)
                .is_some_and(|stored| stored.purged || stored.revoked)
        {
            return true;
        }
    }
    item.opaque_metadata.as_ref().is_some_and(|meta| {
        env.opaque_contents
            .get(&meta.content_ref)
            .is_some_and(|stored| stored.purged || stored.revoked)
    })
}

fn build_segment_from_item(
    item: &DurableHistoryItem,
    input: &ExplicitContextBuildInput<'_>,
    local_env: &mut ContextResolutionEnv,
    excluded_sources: &mut BTreeSet<(String, Option<String>)>,
) -> Result<ContextSegment, ContextV2Error> {
    if let Some(reason) = &item.pre_excluded_reason {
        if item.essential {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!("essential segment '{}' is excluded: {reason}", item.id),
            });
        }
        return Ok(make_excluded_segment(item, reason, excluded_sources));
    }

    if is_item_purged_or_revoked(item, local_env) || item.content_bytes.is_none() {
        if item.essential {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "essential segment '{}' has missing, purged or revoked bytes",
                    item.id
                ),
            });
        }
        let reason = if item.kind == SegmentKind::ProviderOpaque {
            "opaque_bytes_unavailable_reconstructed_from_portable"
        } else {
            "segment_bytes_unavailable"
        };
        return Ok(make_excluded_segment(item, reason, excluded_sources));
    }

    if item.kind == SegmentKind::ProviderOpaque {
        handle_opaque_history_item(item, input, local_env, excluded_sources)
    } else {
        handle_portable_history_item(item, input, local_env, excluded_sources)
    }
}

fn verify_history_item_bytes<'a>(
    item: &'a DurableHistoryItem,
    label: &str,
) -> Result<(&'a [u8], Sha256Digest, u64), ContextV2Error> {
    let Some(bytes) = &item.content_bytes else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("{label} '{}' missing content bytes", item.id),
        });
    };
    let hash = Sha256Digest::from_bytes(bytes);
    if item
        .expected_content_hash
        .is_some_and(|expected| expected != hash)
    {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("{label} '{}' content digest mismatch", item.id),
        });
    }
    let size = u64::try_from(bytes.len()).map_err(|_| ContextV2Error::InvalidManifest {
        reason: format!("{label} '{}' exceeds u64 byte range", item.id),
    })?;
    Ok((bytes.as_slice(), hash, size))
}

fn handle_opaque_history_item(
    item: &DurableHistoryItem,
    input: &ExplicitContextBuildInput<'_>,
    local_env: &mut ContextResolutionEnv,
    excluded_sources: &mut BTreeSet<(String, Option<String>)>,
) -> Result<ContextSegment, ContextV2Error> {
    let Some(meta) = &item.opaque_metadata else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("provider_opaque item '{}' missing opaque_metadata", item.id),
        });
    };
    if meta.provider_profile_ref != input.target.provider_profile_ref
        || meta.dialect_ref != input.target.dialect_ref
    {
        if item.essential {
            return Err(ContextV2Error::DataPolicyConflict {
                reason: format!(
                    "essential provider_opaque '{}' cannot cross provider/dialect boundary",
                    item.id
                ),
            });
        }
        return Ok(make_excluded_segment(
            item,
            "provider_or_dialect_changed_opaque_dropped",
            excluded_sources,
        ));
    }

    if is_opaque_invalidated(
        item,
        meta,
        input.compacted_at_or_before_turn,
        local_env,
        excluded_sources,
    ) {
        if item.essential {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "essential provider_opaque '{}' invalidated by compaction or antecedent change",
                    item.id
                ),
            });
        }
        return Ok(make_excluded_segment(
            item,
            "compaction_reserialization_or_antecedent_changed",
            excluded_sources,
        ));
    }

    let (bytes, hash, size) = verify_history_item_bytes(item, "provider_opaque")?;
    let rev = item
        .source_revision
        .clone()
        .unwrap_or_else(|| "1".to_owned());

    let candidate = ContextSegment {
        id: item.id.clone(),
        kind: item.kind,
        source_ref: item.source_ref.clone(),
        source_revision: Some(rev),
        content_hash: Some(hash),
        selection: SegmentSelection::Included,
        trust: item.trust,
        availability: SegmentAvailability::Opaque,
        reason: None,
        effective_data_policy_ref: item.effective_data_policy_ref.clone(),
        lineage: item.lineage.clone(),
        size_bytes: Some(size),
        declassification_ref: item.declassification_ref.clone(),
        opaque_metadata: Some(meta.clone()),
    };

    local_env.register_opaque_bytes(&meta.content_ref, bytes.to_vec());
    if !item.essential && !item_passes_single_segment_policy(&candidate, input, local_env) {
        return Ok(make_excluded_segment(
            item,
            "excluded_by_data_policy_or_qualification",
            excluded_sources,
        ));
    }
    Ok(candidate)
}

fn handle_portable_history_item(
    item: &DurableHistoryItem,
    input: &ExplicitContextBuildInput<'_>,
    local_env: &mut ContextResolutionEnv,
    excluded_sources: &mut BTreeSet<(String, Option<String>)>,
) -> Result<ContextSegment, ContextV2Error> {
    let (bytes, hash, size) = verify_history_item_bytes(item, "segment")?;
    let Some(rev) = item.source_revision.clone() else {
        return Err(ContextV2Error::ContextLineageIncomplete {
            reason: format!("segment '{}' missing source_revision", item.id),
        });
    };
    if item.lineage.status != ContextLineageStatus::Complete
        || item.effective_data_policy_ref.is_none()
    {
        if item.essential {
            return Err(ContextV2Error::ContextLineageIncomplete {
                reason: format!(
                    "essential segment '{}' lacks complete lineage or policy",
                    item.id
                ),
            });
        }
        return Ok(make_excluded_segment(
            item,
            "incomplete_lineage_or_missing_policy",
            excluded_sources,
        ));
    }
    let candidate = ContextSegment {
        id: item.id.clone(),
        kind: item.kind,
        source_ref: item.source_ref.clone(),
        source_revision: Some(rev.clone()),
        content_hash: Some(hash),
        selection: SegmentSelection::Included,
        trust: item.trust,
        availability: item.availability,
        reason: None,
        effective_data_policy_ref: item.effective_data_policy_ref.clone(),
        lineage: item.lineage.clone(),
        size_bytes: Some(size),
        declassification_ref: item.declassification_ref.clone(),
        opaque_metadata: None,
    };
    local_env.register_segment_bytes(&item.source_ref, &rev, bytes.to_vec());
    if !item.essential && !item_passes_single_segment_policy(&candidate, input, local_env) {
        let excluded = make_excluded_segment(item, "excluded_by_data_policy", excluded_sources);
        return Ok(excluded);
    }
    Ok(candidate)
}

fn is_opaque_invalidated(
    item: &DurableHistoryItem,
    meta: &OpaqueMetadata,
    compacted_at_or_before_turn: Option<u64>,
    env: &ContextResolutionEnv,
    excluded_sources: &BTreeSet<(String, Option<String>)>,
) -> bool {
    if item.invalidated_by_compaction_reserialization {
        return true;
    }
    if compacted_at_or_before_turn.is_some_and(|turn| item.turn_index >= turn) {
        return true;
    }
    if item.lineage.kind != LineageKind::Derived
        || item.lineage.status != ContextLineageStatus::Complete
    {
        return true;
    }
    for src in &item.lineage.source_refs {
        let exact = (src.source_ref.clone(), src.source_revision.clone());
        let any = (src.source_ref.clone(), None);
        if excluded_sources.contains(&exact) || excluded_sources.contains(&any) {
            return true;
        }
        if let Some(rev) = &src.source_revision
            && env
                .purged_or_revoked_sources
                .contains(&(src.source_ref.clone(), rev.clone()))
        {
            return true;
        }
    }
    for dep in &meta.dependency_manifest_refs {
        if let Some(state) = env.known_manifests.get(&dep.manifest_id)
            && (state.original_digest != dep.digest
                || state.current_reserialized_digest != dep.digest
                || state.compacted_or_reserialized
                || state.has_excluded_or_purged_dependency)
        {
            return true;
        }
    }
    false
}

fn make_excluded_segment(
    item: &DurableHistoryItem,
    reason: &str,
    excluded_sources: &mut BTreeSet<(String, Option<String>)>,
) -> ContextSegment {
    excluded_sources.insert((item.source_ref.clone(), item.source_revision.clone()));
    excluded_sources.insert((item.source_ref.clone(), None));
    let size_bytes = item
        .content_bytes
        .as_ref()
        .and_then(|bytes| u64::try_from(bytes.len()).ok());
    ContextSegment {
        id: item.id.clone(),
        kind: item.kind,
        source_ref: item.source_ref.clone(),
        source_revision: item.source_revision.clone(),
        content_hash: item.expected_content_hash,
        selection: SegmentSelection::Excluded,
        trust: item.trust,
        availability: item.availability,
        reason: Some(reason.to_owned()),
        effective_data_policy_ref: item.effective_data_policy_ref.clone(),
        lineage: item.lineage.clone(),
        size_bytes,
        declassification_ref: item.declassification_ref.clone(),
        opaque_metadata: if item.kind == SegmentKind::ProviderOpaque {
            item.opaque_metadata.clone()
        } else {
            None
        },
    }
}

fn item_passes_single_segment_policy(
    candidate: &ContextSegment,
    input: &ExplicitContextBuildInput<'_>,
    local_env: &ContextResolutionEnv,
) -> bool {
    let single_manifest = assemble_manifest(input, vec![candidate.clone()]);
    validate_and_serialize_context_v2(
        &single_manifest,
        input.target,
        input.options,
        local_env,
        None,
    )
    .is_ok()
}

fn assemble_manifest(
    input: &ExplicitContextBuildInput<'_>,
    segments: Vec<ContextSegment>,
) -> ContextManifest {
    ContextManifest {
        schema_version: CONTEXT_SCHEMA_VERSION_V2.to_owned(),
        manifest_id: input.manifest_id,
        invocation_id: input.invocation_id,
        session_id: input.session_id,
        agent_id: input.agent_id,
        role_binding_ref: input.role_binding_ref.to_owned(),
        workflow_run_ref: input.workflow_run_ref.map(str::to_owned),
        model_profile_ref: input.model_profile_ref.to_owned(),
        scope_revision: input.scope_revision,
        trigger_refs: input.trigger_refs.to_vec(),
        segments,
        payload_hash: Sha256Digest::from_bytes(&[]),
        retention_policy_ref: input.retention_policy_ref.to_owned(),
        model_call_id: input.model_call_id,
        action_id: input.action_id,
        invocation_bundle_digest: input.invocation_bundle_digest,
        parent_manifest_id: input.parent_manifest_id,
        provider_profile_ref: input.target.provider_profile_ref.clone(),
        model_id: input.target.model_id.clone(),
        capability_snapshot_ref: input.capability_snapshot_ref.to_owned(),
        context_mode: CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY.to_owned(),
    }
}
