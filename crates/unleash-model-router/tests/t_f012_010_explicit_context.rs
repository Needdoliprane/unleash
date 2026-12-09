// SPDX-License-Identifier: Apache-2.0
//! T-F012-010 / AC-F012-010 / REQ-MODEL-010: Context v2 (`unleash.context.v2`),
//! pre-network remote-continuation rejection, lineage/opaque block validation,
//! compaction re-serialization invalidation, and explicit history reconstruction.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::net::TcpListener;
use unleash_domain::{
    ActionId, AgentId, DataLocality, InvocationId, ManifestId, ModelCallId, SecretRef, SessionId,
    Sha256Digest, TimestampMs,
};
use unleash_model_router::anthropic_transport::MessagesRequest;
use unleash_model_router::context_v2::{
    AllowedDestinations, CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY, CONTEXT_SCHEMA_VERSION_V2,
    ContextDataPolicy, ContextLineageStatus, ContextManifest, ContextResolutionEnv, ContextSegment,
    ContextV2Error, ContextValidationTarget, DeclassificationDecision, DependencyManifestRef,
    DurableHistoryItem, ExplicitContextBuildInput, LineageKind, LineageSource,
    MAX_MANIFEST_SEGMENTS, MAX_OPTIONS_JSON_BYTES, MAX_PROVIDER_EXTENSIONS, OpaqueMetadata,
    PolicyRef, ProviderRequestOptions, RecordedManifestState, RemoteCorrelationMetadata,
    RetentionWindow, SegmentAvailability, SegmentKind, SegmentLineage, SegmentSelection,
    SegmentTrust, SerializedSegmentPayload, StoredContent, reconstruct_explicit_context,
    validate_and_serialize_context_v2, validate_provider_request_options,
};
use unleash_model_router::transport::{FrozenRequest, ProfileRef, TransportError};
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass, canonical_sha256};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const NOW_MS: TimestampMs = TimestampMs::new(1_767_225_600_000);
const OPENAI_PROFILE: &str = "openai.profile.v1";
const OPENAI_DIALECT: &str = "openai_responses/1";
const ANTHROPIC_PROFILE: &str = "anthropic.profile.v1";
const ANTHROPIC_DIALECT: &str = "anthropic_messages/1";

fn policy_ref(id: &str, version: u64, seed: &[u8]) -> PolicyRef {
    PolicyRef {
        id: id.to_owned(),
        version,
        digest: Sha256Digest::from_bytes(seed),
    }
}

fn public_policy() -> ContextDataPolicy {
    ContextDataPolicy::public_approved_remote(policy_ref("policy.public", 1, b"policy-public-v1"))
}

fn local_only_policy() -> ContextDataPolicy {
    ContextDataPolicy::local_only(policy_ref("policy.local_only", 1, b"policy-local-only-v1"))
}

fn protocol_ref() -> PolicyRef {
    policy_ref("protocol.responses.reasoning", 1, b"responses-opaque-v1")
}

fn openai_target() -> ContextValidationTarget {
    ContextValidationTarget {
        provider_profile_ref: OPENAI_PROFILE.to_owned(),
        dialect_ref: OPENAI_DIALECT.to_owned(),
        model_id: "gpt-6.1-sol".to_owned(),
        destination_id: OPENAI_PROFILE.to_owned(),
        target_locality: DataLocality::ApprovedRemote,
        principal_id: Some("actor:human".to_owned()),
        provider_retention_ms: Some(0),
        now_ms: NOW_MS,
    }
}

fn anthropic_target() -> ContextValidationTarget {
    ContextValidationTarget {
        provider_profile_ref: ANTHROPIC_PROFILE.to_owned(),
        dialect_ref: ANTHROPIC_DIALECT.to_owned(),
        model_id: "claude-fable-5-2".to_owned(),
        destination_id: ANTHROPIC_PROFILE.to_owned(),
        target_locality: DataLocality::ApprovedRemote,
        principal_id: Some("actor:human".to_owned()),
        provider_retention_ms: Some(0),
        now_ms: NOW_MS,
    }
}

fn base_env() -> ContextResolutionEnv {
    let mut env = ContextResolutionEnv::strict_manifest_input();
    env.register_policy(public_policy());
    env.register_policy(local_only_policy());
    env.register_opaque_protocol(protocol_ref());
    env
}

fn portable_history_item(
    turn_index: u64,
    id: &str,
    kind: SegmentKind,
    trust: SegmentTrust,
    text: &str,
    policy: &PolicyRef,
) -> DurableHistoryItem {
    let bytes = text.as_bytes().to_vec();
    let hash = Sha256Digest::from_bytes(&bytes);
    let lineage = match kind {
        SegmentKind::Summary => SegmentLineage {
            kind: LineageKind::Derived,
            status: ContextLineageStatus::Complete,
            source_refs: vec![LineageSource {
                source_ref: format!("{id}.source"),
                source_revision: Some("1".to_owned()),
                content_hash: Some(Sha256Digest::from_bytes(b"compacted-source")),
                data_policy_ref: Some(policy.clone()),
            }],
            producer_action_ref: Some(ActionId::from_u128(0x200 + u128::from(turn_index))),
        },
        _ => SegmentLineage {
            kind: LineageKind::Source,
            status: ContextLineageStatus::Complete,
            source_refs: Vec::new(),
            producer_action_ref: None,
        },
    };
    DurableHistoryItem {
        turn_index,
        id: id.to_owned(),
        kind,
        source_ref: format!("obj.{id}"),
        source_revision: Some("1".to_owned()),
        trust,
        availability: SegmentAvailability::Retained,
        effective_data_policy_ref: Some(policy.clone()),
        lineage,
        content_bytes: Some(bytes),
        expected_content_hash: Some(hash),
        declassification_ref: None,
        opaque_metadata: None,
        essential: true,
        invalidated_by_compaction_reserialization: false,
        pre_excluded_reason: None,
    }
}

fn build_input<'a>(
    items: &'a [DurableHistoryItem],
    target: &'a ContextValidationTarget,
    options: &'a ProviderRequestOptions,
    correlation: Option<RemoteCorrelationMetadata>,
    compacted_at_or_before_turn: Option<u64>,
    trigger_refs: &'a [String],
) -> ExplicitContextBuildInput<'a> {
    ExplicitContextBuildInput {
        manifest_id: ManifestId::from_u128(0xA001),
        invocation_id: InvocationId::from_u128(0xA002),
        session_id: SessionId::from_u128(0xA003),
        agent_id: AgentId::from_u128(0xA004),
        role_binding_ref: "role.developer.v1",
        workflow_run_ref: None,
        model_profile_ref: &target.provider_profile_ref,
        scope_revision: 3,
        trigger_refs,
        retention_policy_ref: "retention.default.v1",
        model_call_id: ModelCallId::from_u128(0xA005),
        action_id: ActionId::from_u128(0xA006),
        invocation_bundle_digest: Sha256Digest::from_bytes(b"invocation-bundle"),
        parent_manifest_id: None,
        capability_snapshot_ref: "cap.snapshot.v1",
        history_items: items,
        local_correlation: correlation,
        target,
        options,
        compacted_at_or_before_turn,
    }
}

fn assert_no_continuation_keys_anywhere(value: &Value, forbidden_tokens: &[&str]) -> TestResult {
    let serialized = serde_json::to_string(value)?;
    for token in forbidden_tokens {
        assert!(
            !serialized.contains(token),
            "forbidden token '{token}' leaked into outgoing payload: {serialized}"
        );
    }
    if let Some(obj) = value.as_object() {
        for key in [
            "previous_response_id",
            "conversation",
            "conversation_id",
            "thread_id",
            "session_id",
        ] {
            assert!(
                !obj.contains_key(key),
                "continuation key '{key}' found in object: {serialized}"
            );
        }
    }
    Ok(())
}

fn crash_recovery_items(policy: &PolicyRef) -> Vec<DurableHistoryItem> {
    vec![
        portable_history_item(
            0,
            "sys.instruction",
            SegmentKind::Instruction,
            SegmentTrust::Control,
            "Follow strict repo rules.",
            policy,
        ),
        portable_history_item(
            1,
            "turn.user.initial",
            SegmentKind::Message,
            SegmentTrust::User,
            "Inspect context manifest v2.",
            policy,
        ),
        portable_history_item(
            2,
            "turn.assistant.plan",
            SegmentKind::Message,
            SegmentTrust::Provider,
            "Reading schema and examples.",
            policy,
        ),
        portable_history_item(
            3,
            "turn.tool.output",
            SegmentKind::ToolResult,
            SegmentTrust::Tool,
            "schema_ok=true",
            policy,
        ),
        portable_history_item(
            4,
            "turn.user.resume",
            SegmentKind::Message,
            SegmentTrust::User,
            "Resume after daemon restart.",
            policy,
        ),
    ]
}

// T-F012-010 (1/6): Reprise après crash via mémoire durable Unleash malgré des IDs distants
// périmés dans les métadonnées locales de corrélation.
#[test]
fn t_f012_010_reconstructs_explicit_history_ignoring_stale_remote_metadata_ids() -> TestResult {
    let policy = public_policy().policy_ref;
    let items = crash_recovery_items(&policy);
    let stale_correlation = RemoteCorrelationMetadata {
        last_provider_response_id: Some("resp_stale_missing_999".to_owned()),
        last_provider_conversation_id: Some("conv_stale_missing_888".to_owned()),
        observed_provider_request_ids: vec!["req_crash_777".to_owned()],
        local_observations: BTreeMap::from([(
            "previous_response_id".to_owned(),
            "resp_stale_missing_999".to_owned(),
        )]),
    };
    let triggers = vec!["trigger.crash_recovery".to_owned()];
    let target = openai_target();
    let options = ProviderRequestOptions::default();
    let env = base_env();
    let input = build_input(
        &items,
        &target,
        &options,
        Some(stale_correlation),
        None,
        &triggers,
    );

    let validated = reconstruct_explicit_context(&input, &env)?;
    assert_eq!(validated.manifest.schema_version, CONTEXT_SCHEMA_VERSION_V2);
    assert_eq!(
        validated.manifest.context_mode,
        CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY
    );
    assert_eq!(validated.items.len(), 5);
    assert!(validated.exclusions.is_empty());
    assert_eq!(
        validated
            .local_correlation
            .as_ref()
            .and_then(|corr| corr.last_provider_response_id.as_deref()),
        Some("resp_stale_missing_999")
    );
    assert_eq!(
        validated.manifest.payload_hash,
        canonical_sha256(&validated.explicit_payload_json)?
    );

    let forbidden_tokens = [
        "resp_stale_missing_999",
        "conv_stale_missing_888",
        "req_crash_777",
        "previous_response_id",
        "conversation_id",
        "thread_id",
        "session_id",
    ];
    assert_no_continuation_keys_anywhere(&validated.explicit_payload_json, &forbidden_tokens)?;
    let responses_body = validated.to_openai_responses_body("gpt-6.1-sol", &options)?;
    assert_eq!(responses_body.get("store"), Some(&json!(false)));
    assert_no_continuation_keys_anywhere(&responses_body, &forbidden_tokens)?;

    let profile = openai_profile()?;
    let frozen = FrozenRequest::from_explicit_context(
        "https://localhost:443/v1/responses",
        "gpt-6.1-sol",
        &validated,
        &options,
        profile,
        SecretRef::new("fixture-openai-secret")?,
    )?;
    let wire_body = frozen.request_body();
    assert_no_continuation_keys_anywhere(&wire_body, &forbidden_tokens)?;
    let wire_str = serde_json::to_string(&wire_body)?;
    assert!(wire_str.contains("Resume after daemon restart."));
    assert!(wire_str.contains("schema_ok=true"));
    Ok(())
}

fn openai_profile() -> Result<ProfileRef, TransportError> {
    ProfileRef::new(
        OPENAI_PROFILE,
        1,
        Sha256Digest::from_bytes(b"openai-profile-v1"),
    )
}

fn anthropic_profile() -> Result<ProfileRef, TransportError> {
    ProfileRef::new(
        ANTHROPIC_PROFILE,
        1,
        Sha256Digest::from_bytes(b"anthropic-profile-v1"),
    )
}

fn forbidden_continuation_option_cases() -> Vec<ProviderRequestOptions> {
    vec![
        ProviderRequestOptions {
            previous_response_id: Some("resp_1".to_owned()),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            conversation: Some(json!("conv_1")),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            conversation_id: Some("conv_2".to_owned()),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            thread_id: Some("thread_1".to_owned()),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            session_id: Some("sess_1".to_owned()),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            provider_extensions: BTreeMap::from([(
                "vendor_block".to_owned(),
                json!({"nested": [{"previous_response_id": "resp_nested"}]}),
            )]),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            provider_extensions: BTreeMap::from([(
                "metadata".to_owned(),
                json!({"deep": {"conversation": {"id": "conv_nested"}}}),
            )]),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            provider_extensions: BTreeMap::from([(
                "compat".to_owned(),
                json!({"extra": {"conversationId": "conv_camel"}}),
            )]),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            provider_extensions: BTreeMap::from([(
                "headers_like".to_owned(),
                json!({"Previous-Response-Id": "resp_hyphen"}),
            )]),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            provider_extensions: BTreeMap::from([(
                "upper".to_owned(),
                json!({"THREAD_ID": "thread_upper"}),
            )]),
            ..ProviderRequestOptions::default()
        },
        ProviderRequestOptions {
            provider_extensions: BTreeMap::from([(
                "continuation_wrap".to_owned(),
                json!({"arr": [{"Continuation-Token": "tok_hyphen"}]}),
            )]),
            ..ProviderRequestOptions::default()
        },
    ]
}

fn assert_forbidden_options_rejected(
    bad_options: &ProviderRequestOptions,
    items: &[DurableHistoryItem],
    target: &ContextValidationTarget,
    env: &ContextResolutionEnv,
    validated: &unleash_model_router::context_v2::ValidatedExplicitContext,
    port: u16,
) -> TestResult {
    let triggers = vec!["trigger.user".to_owned()];
    let opt_err = validate_provider_request_options(bad_options)
        .err()
        .ok_or("expected option rejection")?;
    assert_eq!(
        opt_err.reason_code(),
        ReasonCode::RemoteContextReferenceForbidden
    );
    assert_eq!(opt_err.error_code(), ErrorCode::CapabilityDenied);
    assert_eq!(opt_err.retry_class(), RetryClass::Never);

    let build_err = reconstruct_explicit_context(
        &build_input(items, target, bad_options, None, None, &triggers),
        env,
    )
    .err()
    .ok_or("expected reconstruction rejection")?;
    assert_eq!(
        build_err.reason_code(),
        ReasonCode::RemoteContextReferenceForbidden
    );

    let secret = SecretRef::new("fixture-secret")?;
    let req_err = FrozenRequest::from_explicit_context(
        &format!("https://localhost:{port}/v1/responses"),
        "gpt-6.1-sol",
        validated,
        bad_options,
        openai_profile()?,
        secret.clone(),
    )
    .err()
    .ok_or("expected FrozenRequest rejection")?;
    assert!(matches!(
        req_err,
        TransportError::RemoteContextReferenceForbidden
    ));

    let opt_req_err = FrozenRequest::new_with_options(
        &format!("https://localhost:{port}/v1/responses"),
        "gpt-6.1-sol",
        "hello",
        bad_options,
        openai_profile()?,
        secret.clone(),
    )
    .err()
    .ok_or("expected FrozenRequest::new_with_options rejection")?;
    assert!(matches!(
        opt_req_err,
        TransportError::RemoteContextReferenceForbidden
    ));

    let msg_err = MessagesRequest::new_with_options(
        &format!("https://localhost:{port}/v1/messages"),
        "claude-fable-5-2",
        "hello",
        bad_options,
        anthropic_profile()?,
        secret.clone(),
    )
    .err()
    .ok_or("expected MessagesRequest rejection")?;
    assert!(matches!(
        msg_err,
        TransportError::RemoteContextReferenceForbidden
    ));

    let msg_ctx_err = MessagesRequest::from_explicit_context(
        &format!("https://localhost:{port}/v1/messages"),
        "claude-fable-5-2",
        validated,
        bad_options,
        anthropic_profile()?,
        secret,
    )
    .err()
    .ok_or("expected MessagesRequest::from_explicit_context rejection")?;
    assert!(matches!(
        msg_ctx_err,
        TransportError::RemoteContextReferenceForbidden
    ));
    Ok(())
}

// T-F012-010 (2/6): Refus pré-réseau de toute continuation distante dans les options normales
// et dans toute extension fournisseur imbriquée, avec zéro connexion TCP ouverte.
#[tokio::test]
async fn t_f012_010_rejects_remote_continuation_in_options_and_nested_extensions() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let policy = public_policy().policy_ref;
    let items = vec![portable_history_item(
        0,
        "sys",
        SegmentKind::Instruction,
        SegmentTrust::Control,
        "Explicit only.",
        &policy,
    )];
    let triggers = vec!["trigger.user".to_owned()];
    let target = openai_target();
    let env = base_env();
    let clean_opts = ProviderRequestOptions::default();
    let validated = reconstruct_explicit_context(
        &build_input(&items, &target, &clean_opts, None, None, &triggers),
        &env,
    )?;

    for bad_options in &forbidden_continuation_option_cases() {
        assert_forbidden_options_rejected(bad_options, &items, &target, &env, &validated, port)?;
    }

    let null_json_opt = ProviderRequestOptions::from_json_str(r#"{"previous_response_id": null}"#);
    assert!(matches!(
        null_json_opt,
        Err(ContextV2Error::RemoteContextReferenceForbidden { .. })
    ));

    let store_true = ProviderRequestOptions {
        store: Some(true),
        ..ProviderRequestOptions::default()
    };
    assert!(
        validated
            .to_openai_responses_body("gpt-6.1-sol", &store_true)
            .is_err()
    );

    let mut deep_val = json!({"leaf": true});
    for _ in 0..40 {
        deep_val = json!({"wrapper": deep_val});
    }
    let deep_opts = ProviderRequestOptions {
        provider_extensions: BTreeMap::from([("deep".to_owned(), deep_val)]),
        ..ProviderRequestOptions::default()
    };
    assert!(validate_provider_request_options(&deep_opts).is_err());

    assert!(
        tokio::time::timeout(Duration::from_millis(80), listener.accept())
            .await
            .is_err(),
        "no TCP socket connection may open when remote continuation is rejected"
    );
    Ok(())
}

fn valid_standalone_manifest() -> ContextManifest {
    let policy = public_policy().policy_ref;
    let bytes = b"explicit instruction";
    let hash = Sha256Digest::from_bytes(bytes);
    ContextManifest {
        schema_version: CONTEXT_SCHEMA_VERSION_V2.to_owned(),
        manifest_id: ManifestId::from_u128(0xB001),
        invocation_id: InvocationId::from_u128(0xB002),
        session_id: SessionId::from_u128(0xB003),
        agent_id: AgentId::from_u128(0xB004),
        role_binding_ref: "role.dev.v1".to_owned(),
        workflow_run_ref: None,
        model_profile_ref: OPENAI_PROFILE.to_owned(),
        scope_revision: 1,
        trigger_refs: vec!["trigger.user".to_owned()],
        segments: vec![ContextSegment {
            id: "seg.instruction".to_owned(),
            kind: SegmentKind::Instruction,
            source_ref: "obj.instruction".to_owned(),
            source_revision: Some("1".to_owned()),
            content_hash: Some(hash),
            selection: SegmentSelection::Included,
            trust: SegmentTrust::Control,
            availability: SegmentAvailability::Retained,
            reason: None,
            effective_data_policy_ref: Some(policy),
            lineage: SegmentLineage {
                kind: LineageKind::Source,
                status: ContextLineageStatus::Complete,
                source_refs: Vec::new(),
                producer_action_ref: None,
            },
            size_bytes: Some(u64::try_from(bytes.len()).unwrap_or(0)),
            declassification_ref: None,
            opaque_metadata: None,
        }],
        payload_hash: Sha256Digest::from_bytes(b"placeholder"),
        retention_policy_ref: "retention.v1".to_owned(),
        model_call_id: ModelCallId::from_u128(0xB005),
        action_id: ActionId::from_u128(0xB006),
        invocation_bundle_digest: Sha256Digest::from_bytes(b"bundle"),
        parent_manifest_id: None,
        provider_profile_ref: OPENAI_PROFILE.to_owned(),
        model_id: "gpt-6.1-sol".to_owned(),
        capability_snapshot_ref: "cap.v1".to_owned(),
        context_mode: CONTEXT_MODE_EXPLICIT_UNLEASH_HISTORY.to_owned(),
    }
}

fn assert_rejects_v1_and_bad_modes(base_json: &Value) -> TestResult {
    let mut v1_str = base_json.clone();
    if let Some(obj) = v1_str.as_object_mut() {
        obj.insert("schema_version".to_owned(), json!("unleash.context.v1"));
    }
    let err_v1 = ContextManifest::from_json_value(&v1_str)
        .err()
        .ok_or("expected v1 string rejection")?;
    assert!(matches!(
        err_v1,
        ContextV2Error::UnsupportedSchemaVersion { .. }
    ));
    assert_eq!(err_v1.reason_code(), ReasonCode::ContextLineageIncomplete);

    let v1_int = json!({
        "schema_version": 1,
        "session_id": "00000000-0000-4000-8000-000000000003",
        "entries": []
    });
    assert!(matches!(
        ContextManifest::from_json_value(&v1_int),
        Err(ContextV2Error::UnsupportedSchemaVersion { .. })
    ));

    let mut remote_mode = base_json.clone();
    if let Some(obj) = remote_mode.as_object_mut() {
        obj.insert("context_mode".to_owned(), json!("remote_continuation"));
    }
    let err_mode = ContextManifest::from_json_value(&remote_mode)
        .err()
        .ok_or("expected remote context_mode rejection")?;
    assert_eq!(
        err_mode.reason_code(),
        ReasonCode::RemoteContextReferenceForbidden
    );
    Ok(())
}

fn cyclic_manifest(env: &mut ContextResolutionEnv) -> ContextManifest {
    let mut cyclic = valid_standalone_manifest();
    let policy = public_policy().policy_ref;
    let first_bytes = b"seg-a";
    let second_bytes = b"seg-b";
    env.register_segment_bytes("obj.a", "1", first_bytes.to_vec());
    env.register_segment_bytes("obj.b", "1", second_bytes.to_vec());
    cyclic.segments.push(ContextSegment {
        id: "seg.a".to_owned(),
        kind: SegmentKind::Document,
        source_ref: "obj.a".to_owned(),
        source_revision: Some("1".to_owned()),
        content_hash: Some(Sha256Digest::from_bytes(first_bytes)),
        selection: SegmentSelection::Included,
        trust: SegmentTrust::Document,
        availability: SegmentAvailability::Retained,
        reason: None,
        effective_data_policy_ref: Some(policy.clone()),
        lineage: SegmentLineage {
            kind: LineageKind::Derived,
            status: ContextLineageStatus::Complete,
            source_refs: vec![LineageSource {
                source_ref: "obj.b".to_owned(),
                source_revision: Some("1".to_owned()),
                content_hash: Some(Sha256Digest::from_bytes(second_bytes)),
                data_policy_ref: Some(policy.clone()),
            }],
            producer_action_ref: Some(ActionId::from_u128(0xB101)),
        },
        size_bytes: Some(u64::try_from(first_bytes.len()).unwrap_or(0)),
        declassification_ref: None,
        opaque_metadata: None,
    });
    cyclic.segments.push(ContextSegment {
        id: "seg.b".to_owned(),
        kind: SegmentKind::Document,
        source_ref: "obj.b".to_owned(),
        source_revision: Some("1".to_owned()),
        content_hash: Some(Sha256Digest::from_bytes(second_bytes)),
        selection: SegmentSelection::Included,
        trust: SegmentTrust::Document,
        availability: SegmentAvailability::Retained,
        reason: None,
        effective_data_policy_ref: Some(policy.clone()),
        lineage: SegmentLineage {
            kind: LineageKind::Derived,
            status: ContextLineageStatus::Complete,
            source_refs: vec![LineageSource {
                source_ref: "obj.a".to_owned(),
                source_revision: Some("1".to_owned()),
                content_hash: Some(Sha256Digest::from_bytes(first_bytes)),
                data_policy_ref: Some(policy),
            }],
            producer_action_ref: Some(ActionId::from_u128(0xB102)),
        },
        size_bytes: Some(u64::try_from(second_bytes.len()).unwrap_or(0)),
        declassification_ref: None,
        opaque_metadata: None,
    });
    cyclic
}

// T-F012-010 (3/6): Rejet pré-réseau des manifests v1, mode non explicite, filiation inconnue,
// dérivé sans antécédent, cycle et segment purgé inclus.
#[test]
fn t_f012_010_rejects_v1_manifest_non_explicit_mode_and_incomplete_lineage() -> TestResult {
    let example_str = include_str!("../../../.claude/examples/context-manifest.json");
    let example_json: Value = serde_json::from_str(example_str)?;
    assert_rejects_v1_and_bad_modes(&example_json)?;

    let mut env = base_env();
    env.register_segment_bytes("obj.instruction", "1", b"explicit instruction".to_vec());
    let target = openai_target();
    let opts = ProviderRequestOptions::default();

    let mut unknown_lineage = valid_standalone_manifest();
    if let Some(seg) = unknown_lineage.segments.first_mut() {
        seg.lineage.status = ContextLineageStatus::Unknown;
    }
    let err = validate_and_serialize_context_v2(&unknown_lineage, &target, &opts, &env, None)
        .err()
        .ok_or("expected unknown lineage rejection")?;
    assert_eq!(err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let mut derived_no_sources = valid_standalone_manifest();
    if let Some(seg) = derived_no_sources.segments.first_mut() {
        seg.kind = SegmentKind::Summary;
        seg.lineage.kind = LineageKind::Derived;
        seg.lineage.source_refs.clear();
        seg.lineage.producer_action_ref = Some(ActionId::from_u128(0xB099));
    }
    let err = validate_and_serialize_context_v2(&derived_no_sources, &target, &opts, &env, None)
        .err()
        .ok_or("expected derived-without-sources rejection")?;
    assert_eq!(err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let mut source_with_parents = valid_standalone_manifest();
    if let Some(seg) = source_with_parents.segments.first_mut() {
        seg.lineage.source_refs.push(LineageSource {
            source_ref: "other".to_owned(),
            source_revision: Some("1".to_owned()),
            content_hash: Some(Sha256Digest::from_bytes(b"other")),
            data_policy_ref: Some(public_policy().policy_ref),
        });
    }
    assert_eq!(
        validate_and_serialize_context_v2(&source_with_parents, &target, &opts, &env, None)
            .err()
            .ok_or("expected source-with-parents rejection")?
            .reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    let cyclic = cyclic_manifest(&mut env);
    let cycle_err = validate_and_serialize_context_v2(&cyclic, &target, &opts, &env, None)
        .err()
        .ok_or("expected cycle rejection")?;
    assert_eq!(
        cycle_err.reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    let mut purged_included = valid_standalone_manifest();
    if let Some(seg) = purged_included.segments.first_mut() {
        seg.availability = SegmentAvailability::Purged;
    }
    let purged_err =
        validate_and_serialize_context_v2(&purged_included, &target, &opts, &env, None)
            .err()
            .ok_or("expected purged included segment rejection")?;
    assert_eq!(
        purged_err.reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    let mut missing_policy = valid_standalone_manifest();
    if let Some(seg) = missing_policy.segments.first_mut() {
        seg.effective_data_policy_ref = None;
    }
    let pol_err = validate_and_serialize_context_v2(&missing_policy, &target, &opts, &env, None)
        .err()
        .ok_or("expected missing effective_data_policy_ref rejection")?;
    assert_eq!(pol_err.reason_code(), ReasonCode::DataPolicyConflict);

    let mut opaque_no_meta = valid_standalone_manifest();
    if let Some(seg) = opaque_no_meta.segments.first_mut() {
        seg.kind = SegmentKind::ProviderOpaque;
        seg.availability = SegmentAvailability::Opaque;
        seg.lineage.kind = LineageKind::Derived;
        seg.lineage.source_refs.push(LineageSource {
            source_ref: "obj.other".to_owned(),
            source_revision: Some("1".to_owned()),
            content_hash: Some(Sha256Digest::from_bytes(b"other")),
            data_policy_ref: Some(public_policy().policy_ref),
        });
        seg.lineage.producer_action_ref = Some(ActionId::from_u128(0xB0AA));
    }
    let opaque_err = validate_and_serialize_context_v2(&opaque_no_meta, &target, &opts, &env, None)
        .err()
        .ok_or("expected opaque_metadata missing rejection")?;
    assert_eq!(
        opaque_err.reason_code(),
        ReasonCode::ContextLineageIncomplete
    );
    Ok(())
}

fn retained_source_segment(
    id: &str,
    kind: SegmentKind,
    source_ref: &str,
    trust: SegmentTrust,
    bytes: &[u8],
    policy: PolicyRef,
) -> ContextSegment {
    ContextSegment {
        id: id.to_owned(),
        kind,
        source_ref: source_ref.to_owned(),
        source_revision: Some("1".to_owned()),
        content_hash: Some(Sha256Digest::from_bytes(bytes)),
        selection: SegmentSelection::Included,
        trust,
        availability: SegmentAvailability::Retained,
        reason: None,
        effective_data_policy_ref: Some(policy),
        lineage: SegmentLineage {
            kind: LineageKind::Source,
            status: ContextLineageStatus::Complete,
            source_refs: Vec::new(),
            producer_action_ref: None,
        },
        size_bytes: Some(u64::try_from(bytes.len()).unwrap_or(0)),
        declassification_ref: None,
        opaque_metadata: None,
    }
}

fn setup_opaque_fixture() -> (
    ContextManifest,
    ContextResolutionEnv,
    ManifestId,
    Sha256Digest,
) {
    let policy = public_policy().policy_ref;
    let instr_bytes = b"system instruction";
    let user_bytes = b"user question";
    let opaque_bytes = b"encrypted-provider-reasoning-bytes-v1";
    let dep_manifest_id = ManifestId::from_u128(0xC099);
    let dep_digest = Sha256Digest::from_bytes(b"producer-manifest-snapshot");

    let mut env = base_env();
    env.register_segment_bytes("obj.instr", "1", instr_bytes.to_vec());
    env.register_segment_bytes("obj.user", "1", user_bytes.to_vec());
    env.register_opaque_bytes("opaque://responses/call-1/block-0", opaque_bytes.to_vec());
    env.register_manifest_state(RecordedManifestState::intact(dep_manifest_id, dep_digest));

    let seg_instr = retained_source_segment(
        "seg.instr",
        SegmentKind::Instruction,
        "obj.instr",
        SegmentTrust::Control,
        instr_bytes,
        policy.clone(),
    );
    let seg_user = retained_source_segment(
        "seg.user",
        SegmentKind::Message,
        "obj.user",
        SegmentTrust::User,
        user_bytes,
        policy.clone(),
    );
    let seg_opaque = ContextSegment {
        id: "seg.opaque".to_owned(),
        kind: SegmentKind::ProviderOpaque,
        source_ref: "obj.opaque".to_owned(),
        source_revision: Some("1".to_owned()),
        content_hash: Some(Sha256Digest::from_bytes(opaque_bytes)),
        selection: SegmentSelection::Included,
        trust: SegmentTrust::Provider,
        availability: SegmentAvailability::Opaque,
        reason: None,
        effective_data_policy_ref: Some(policy.clone()),
        lineage: SegmentLineage {
            kind: LineageKind::Derived,
            status: ContextLineageStatus::Complete,
            source_refs: vec![LineageSource {
                source_ref: "obj.user".to_owned(),
                source_revision: Some("1".to_owned()),
                content_hash: Some(Sha256Digest::from_bytes(user_bytes)),
                data_policy_ref: Some(policy),
            }],
            producer_action_ref: Some(ActionId::from_u128(0xC050)),
        },
        size_bytes: Some(u64::try_from(opaque_bytes.len()).unwrap_or(0)),
        declassification_ref: None,
        opaque_metadata: Some(OpaqueMetadata {
            provider_profile_ref: OPENAI_PROFILE.to_owned(),
            dialect_ref: OPENAI_DIALECT.to_owned(),
            origin_model_call_id: ModelCallId::from_u128(0xC051),
            content_ref: "opaque://responses/call-1/block-0".to_owned(),
            protocol_purpose: "reasoning_continuity".to_owned(),
            protocol_qualification_ref: protocol_ref(),
            dependency_manifest_refs: vec![DependencyManifestRef {
                manifest_id: dep_manifest_id,
                digest: dep_digest,
            }],
        }),
    };

    let mut manifest = valid_standalone_manifest();
    manifest.manifest_id = ManifestId::from_u128(0xC001);
    manifest.model_call_id = ModelCallId::from_u128(0xC005);
    manifest.action_id = ActionId::from_u128(0xC006);
    manifest.segments = vec![seg_instr, seg_user, seg_opaque];
    (manifest, env, dep_manifest_id, dep_digest)
}

fn opaque_provider_switch_items(manifest: &ContextManifest) -> TestResult<Vec<DurableHistoryItem>> {
    let policy = public_policy().policy_ref;
    let opaque_seg = manifest.segments.get(2).ok_or("opaque segment missing")?;
    Ok(vec![
        portable_history_item(
            0,
            "seg.instr",
            SegmentKind::Instruction,
            SegmentTrust::Control,
            "system instruction",
            &policy,
        ),
        portable_history_item(
            1,
            "seg.user",
            SegmentKind::Message,
            SegmentTrust::User,
            "user question",
            &policy,
        ),
        DurableHistoryItem {
            turn_index: 2,
            id: "seg.opaque".to_owned(),
            kind: SegmentKind::ProviderOpaque,
            source_ref: "obj.opaque".to_owned(),
            source_revision: Some("1".to_owned()),
            trust: SegmentTrust::Provider,
            availability: SegmentAvailability::Opaque,
            effective_data_policy_ref: Some(policy),
            lineage: opaque_seg.lineage.clone(),
            content_bytes: Some(b"encrypted-provider-reasoning-bytes-v1".to_vec()),
            expected_content_hash: Some(Sha256Digest::from_bytes(
                b"encrypted-provider-reasoning-bytes-v1",
            )),
            declassification_ref: None,
            opaque_metadata: opaque_seg.opaque_metadata.clone(),
            essential: false,
            invalidated_by_compaction_reserialization: false,
            pre_excluded_reason: None,
        },
    ])
}

// T-F012-010 (4/6): Un bloc `provider_opaque` qualifié est réémis uniquement sur le même
// profil/dialecte avec ses octets exacts et des antécédents non exclus ; perdu, antécédent
// exclu/purgé ou changement de fournisseur => refus pré-réseau / reconstruction portable seule.
#[test]
fn t_f012_010_opaque_block_requires_exact_provider_bytes_and_unexcluded_ancestors() -> TestResult {
    let (manifest, env, dep_manifest_id, dep_digest) = setup_opaque_fixture();
    let target = openai_target();
    let opts = ProviderRequestOptions::default();

    let ok = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)?;
    assert_eq!(ok.items.len(), 3);
    assert!(matches!(
        ok.items.get(2).map(|item| &item.payload),
        Some(SerializedSegmentPayload::ProviderOpaqueBytes {
            provider_profile_ref,
            dialect_ref,
            ..
        }) if provider_profile_ref == OPENAI_PROFILE && dialect_ref == OPENAI_DIALECT
    ));
    let responses_body = ok.to_openai_responses_body("gpt-6.1-sol", &opts)?;
    assert_no_continuation_keys_anywhere(&responses_body, &["previous_response_id"])?;

    let mut env_lost = env.clone();
    env_lost.opaque_contents.clear();
    let lost_err = validate_and_serialize_context_v2(&manifest, &target, &opts, &env_lost, None)
        .err()
        .ok_or("expected lost opaque bytes rejection")?;
    assert_eq!(lost_err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let mut excluded_antecedent = manifest.clone();
    if let Some(user_seg) = excluded_antecedent.segments.get_mut(1) {
        user_seg.selection = SegmentSelection::Excluded;
        user_seg.reason = Some("excluded by user".to_owned());
    }
    let excl_err =
        validate_and_serialize_context_v2(&excluded_antecedent, &target, &opts, &env, None)
            .err()
            .ok_or("expected excluded antecedent rejection")?;
    assert_eq!(excl_err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let mut env_purged = env.clone();
    env_purged.register_manifest_state(RecordedManifestState {
        manifest_id: dep_manifest_id,
        original_digest: dep_digest,
        current_reserialized_digest: dep_digest,
        compacted_or_reserialized: false,
        has_excluded_or_purged_dependency: true,
    });
    let purged_err =
        validate_and_serialize_context_v2(&manifest, &target, &opts, &env_purged, None)
            .err()
            .ok_or("expected purged dependency rejection")?;
    assert_eq!(
        purged_err.reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    let other_target = anthropic_target();
    let cross_err = validate_and_serialize_context_v2(&manifest, &other_target, &opts, &env, None)
        .err()
        .ok_or("expected cross-provider opaque rejection")?;
    assert_eq!(cross_err.reason_code(), ReasonCode::DataPolicyConflict);

    let switched_items = opaque_provider_switch_items(&manifest)?;
    let triggers = vec!["trigger.fallback".to_owned()];
    let switched = reconstruct_explicit_context(
        &build_input(&switched_items, &other_target, &opts, None, None, &triggers),
        &env,
    )?;
    assert_eq!(switched.items.len(), 2);
    assert_eq!(switched.exclusions.len(), 1);
    assert!(
        switched
            .items
            .iter()
            .all(|item| item.kind != SegmentKind::ProviderOpaque)
    );
    let msg_req = MessagesRequest::from_explicit_context(
        "https://localhost:443/v1/messages",
        "claude-fable-5-2",
        &switched,
        &opts,
        anthropic_profile()?,
        SecretRef::new("fixture-anthropic-secret")?,
    )?;
    assert_no_continuation_keys_anywhere(
        &msg_req.request_body(),
        &[
            "encrypted-provider-reasoning-bytes-v1",
            "previous_response_id",
        ],
    )?;
    Ok(())
}

fn make_opaque_history_item(
    turn_index: u64,
    id: &str,
    dep_manifest_id: ManifestId,
    dep_digest: Sha256Digest,
    policy: &PolicyRef,
    essential: bool,
) -> DurableHistoryItem {
    let bytes = format!("opaque-bytes-{id}").into_bytes();
    let hash = Sha256Digest::from_bytes(&bytes);
    DurableHistoryItem {
        turn_index,
        id: id.to_owned(),
        kind: SegmentKind::ProviderOpaque,
        source_ref: format!("obj.{id}"),
        source_revision: Some("1".to_owned()),
        trust: SegmentTrust::Provider,
        availability: SegmentAvailability::Opaque,
        effective_data_policy_ref: Some(policy.clone()),
        lineage: SegmentLineage {
            kind: LineageKind::Derived,
            status: ContextLineageStatus::Complete,
            source_refs: vec![LineageSource {
                source_ref: "obj.turn1.summary".to_owned(),
                source_revision: Some("1".to_owned()),
                content_hash: Some(Sha256Digest::from_bytes(b"Summary of turn 1")),
                data_policy_ref: Some(policy.clone()),
            }],
            producer_action_ref: Some(ActionId::from_u128(0xD100 + u128::from(turn_index))),
        },
        content_bytes: Some(bytes),
        expected_content_hash: Some(hash),
        declassification_ref: None,
        opaque_metadata: Some(OpaqueMetadata {
            provider_profile_ref: OPENAI_PROFILE.to_owned(),
            dialect_ref: OPENAI_DIALECT.to_owned(),
            origin_model_call_id: ModelCallId::from_u128(0xD200 + u128::from(turn_index)),
            content_ref: format!("opaque://responses/{id}"),
            protocol_purpose: "reasoning_continuity".to_owned(),
            protocol_qualification_ref: protocol_ref(),
            dependency_manifest_refs: vec![DependencyManifestRef {
                manifest_id: dep_manifest_id,
                digest: dep_digest,
            }],
        }),
        essential,
        invalidated_by_compaction_reserialization: false,
        pre_excluded_reason: None,
    }
}

fn compaction_history_items(
    dep_manifest_id: ManifestId,
    dep_digest: Sha256Digest,
    policy: &PolicyRef,
) -> Vec<DurableHistoryItem> {
    vec![
        portable_history_item(
            0,
            "turn0.instr",
            SegmentKind::Instruction,
            SegmentTrust::Control,
            "Keep invariants intact.",
            policy,
        ),
        portable_history_item(
            1,
            "turn1.summary",
            SegmentKind::Summary,
            SegmentTrust::Document,
            "Summary of turn 1",
            policy,
        ),
        make_opaque_history_item(
            2,
            "turn2.opaque",
            dep_manifest_id,
            dep_digest,
            policy,
            false,
        ),
        portable_history_item(
            3,
            "turn3.assistant",
            SegmentKind::Message,
            SegmentTrust::Provider,
            "Verified step 3.",
            policy,
        ),
        make_opaque_history_item(
            4,
            "turn4.opaque",
            dep_manifest_id,
            dep_digest,
            policy,
            false,
        ),
        portable_history_item(
            5,
            "turn5.user",
            SegmentKind::Message,
            SegmentTrust::User,
            "Continue to step 6.",
            policy,
        ),
    ]
}

// T-F012-010 (5/6): Une compaction Unleash d'un tour antérieur modifiant la resérialisation
// invalide et retire TOUS les blocs `provider_opaque` postérieurs ; si un segment essentiel
// manque, échec explicite `ContextLineageIncomplete` sans invention de contenu.
#[test]
fn t_f012_010_compaction_reserialization_drops_subsequent_opaque_blocks() -> TestResult {
    let policy = public_policy().policy_ref;
    let dep_manifest_id = ManifestId::from_u128(0xD099);
    let dep_digest = Sha256Digest::from_bytes(b"pre-compaction-manifest");
    let mut env = base_env();
    env.register_manifest_state(RecordedManifestState {
        manifest_id: dep_manifest_id,
        original_digest: dep_digest,
        current_reserialized_digest: Sha256Digest::from_bytes(b"post-compaction-manifest"),
        compacted_or_reserialized: true,
        has_excluded_or_purged_dependency: false,
    });

    let items = compaction_history_items(dep_manifest_id, dep_digest, &policy);
    let target = openai_target();
    let opts = ProviderRequestOptions::default();
    let triggers = vec!["trigger.compaction_resume".to_owned()];

    let reconstructed = reconstruct_explicit_context(
        &build_input(&items, &target, &opts, None, Some(1), &triggers),
        &env,
    )?;
    assert_eq!(reconstructed.items.len(), 4);
    assert_eq!(reconstructed.exclusions.len(), 2);
    assert!(
        reconstructed
            .items
            .iter()
            .all(|item| item.kind != SegmentKind::ProviderOpaque),
        "no opaque block subsequent to compaction may be re-emitted"
    );
    let body = reconstructed.to_openai_responses_body("gpt-6.1-sol", &opts)?;
    assert_no_continuation_keys_anywhere(
        &body,
        &[
            "opaque-bytes-turn2",
            "opaque-bytes-turn4",
            "encrypted_content",
        ],
    )?;

    let (opaque_manifest, mut env_compacted, opaque_dep_id, opaque_dep_digest) =
        setup_opaque_fixture();
    env_compacted.register_manifest_state(RecordedManifestState {
        manifest_id: opaque_dep_id,
        original_digest: opaque_dep_digest,
        current_reserialized_digest: Sha256Digest::from_bytes(b"reserialized-after-compaction"),
        compacted_or_reserialized: true,
        has_excluded_or_purged_dependency: false,
    });
    let val_err =
        validate_and_serialize_context_v2(&opaque_manifest, &target, &opts, &env_compacted, None)
            .err()
            .ok_or("expected rejection of opaque block invalidated by compaction")?;
    assert_eq!(val_err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let mut missing_essential = items;
    if let Some(essential_item) = missing_essential.get_mut(3) {
        essential_item.availability = SegmentAvailability::Purged;
        essential_item.content_bytes = None;
    }
    let missing_err = reconstruct_explicit_context(
        &build_input(&missing_essential, &target, &opts, None, Some(1), &triggers),
        &env,
    )
    .err()
    .ok_or("expected ContextLineageIncomplete when essential segment is missing")?;
    assert_eq!(
        missing_err.reason_code(),
        ReasonCode::ContextLineageIncomplete
    );
    Ok(())
}

// T-F012-010 (6/6): Parse et valide la fixture canonique `.claude/examples/context-manifest.json`
// contre la struct fermée, le JSON Schema 2020-12 et les règles de localité.
#[test]
fn t_f012_010_validates_dossier_context_manifest_v2_example() -> TestResult {
    let example_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.claude/examples/context-manifest.json");
    let schema_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.claude/schemas/context-manifest.schema.json");
    let example_raw = std::fs::read_to_string(&example_path)?;
    assert_eq!(
        example_raw,
        include_str!("../../../.claude/examples/context-manifest.json")
    );
    let schema_raw = std::fs::read_to_string(&schema_path)?;

    let example_value: Value = serde_json::from_str(&example_raw)?;
    let schema_value: Value = serde_json::from_str(&schema_raw)?;
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema_value)
        .map_err(|err| format!("schema build error: {err}"))?;
    assert!(
        validator.is_valid(&example_value),
        "dossier example must match context-manifest.schema.json"
    );

    let manifest = ContextManifest::from_json_str(&example_raw)?;
    let round_trip = serde_json::to_value(&manifest)?;
    assert_eq!(round_trip, example_value);
    assert!(validator.is_valid(&round_trip));

    let mut env = ContextResolutionEnv::synthetic_fixture();
    let fixture_public = PolicyRef {
        id: "fixture.policy.public".to_owned(),
        version: 1,
        digest: "sha256:1111111111111111111111111111111111111111111111111111111111111111"
            .parse()?,
    };
    let fixture_local = PolicyRef {
        id: "fixture.policy.local_only".to_owned(),
        version: 1,
        digest: "sha256:2222222222222222222222222222222222222222222222222222222222222222"
            .parse()?,
    };
    env.register_policy(ContextDataPolicy::public_approved_remote(fixture_public));
    env.register_policy(ContextDataPolicy::local_only(fixture_local));

    let local_target = ContextValidationTarget {
        provider_profile_ref: "fixture.provider.synthetic.v1".to_owned(),
        dialect_ref: "synthetic/1".to_owned(),
        model_id: "fixture.synthetic-model".to_owned(),
        destination_id: "fixture.provider.synthetic.v1".to_owned(),
        target_locality: DataLocality::LocalOnly,
        principal_id: None,
        provider_retention_ms: None,
        now_ms: NOW_MS,
    };
    let opts = ProviderRequestOptions::default();
    let validated = validate_and_serialize_context_v2(&manifest, &local_target, &opts, &env, None)?;
    assert_eq!(validated.manifest_digest, canonical_sha256(&manifest)?);
    assert_eq!(validated.items.len(), 2);
    assert_eq!(validated.exclusions.len(), 1);
    assert_eq!(
        validated.exclusions.first().map(|ex| ex.id.as_str()),
        Some("fixture.local.document")
    );

    let mut remote_target = local_target;
    remote_target.target_locality = DataLocality::ApprovedRemote;
    let conflict = validate_and_serialize_context_v2(&manifest, &remote_target, &opts, &env, None)
        .err()
        .ok_or("local_only summary must not leave to approved_remote target")?;
    assert_eq!(conflict.reason_code(), ReasonCode::DataPolicyConflict);
    Ok(())
}

fn summary_manifest_for_declassification(
    summary_bytes: &[u8],
    derived_policy: PolicyRef,
    source_policy: PolicyRef,
) -> ContextManifest {
    let mut manifest = valid_standalone_manifest();
    manifest.segments = vec![ContextSegment {
        id: "seg.summary".to_owned(),
        kind: SegmentKind::Summary,
        source_ref: "obj.summary".to_owned(),
        source_revision: Some("1".to_owned()),
        content_hash: Some(Sha256Digest::from_bytes(summary_bytes)),
        selection: SegmentSelection::Included,
        trust: SegmentTrust::Document,
        availability: SegmentAvailability::Retained,
        reason: None,
        effective_data_policy_ref: Some(derived_policy),
        lineage: SegmentLineage {
            kind: LineageKind::Derived,
            status: ContextLineageStatus::Complete,
            source_refs: vec![LineageSource {
                source_ref: "obj.secret_doc".to_owned(),
                source_revision: Some("1".to_owned()),
                content_hash: Some(Sha256Digest::from_bytes(b"local doc")),
                data_policy_ref: Some(source_policy),
            }],
            producer_action_ref: Some(ActionId::from_u128(0xE001)),
        },
        size_bytes: Some(u64::try_from(summary_bytes.len()).unwrap_or(0)),
        declassification_ref: None,
        opaque_metadata: None,
    }];
    manifest
}

// T-F012-010 (7): Conflits de rétention, destination spécifique et déclassification humaine.
#[test]
fn t_f012_010_enforces_retention_destination_and_human_declassification_authority() -> TestResult {
    let local_pol = local_only_policy();
    let restricted_pol = ContextDataPolicy::approved_remote(
        policy_ref("policy.specific", 1, b"policy-specific-v1"),
        AllowedDestinations::Specific {
            destinations: BTreeSet::from([OPENAI_PROFILE.to_owned()]),
        },
    );
    let mut env = ContextResolutionEnv::strict_manifest_input();
    env.register_policy(ContextDataPolicy {
        provider_retention: RetentionWindow {
            min_retention_ms: Some(10_000),
            max_retention_ms: Some(5_000),
        },
        ..local_pol.clone()
    });
    env.register_policy(restricted_pol.clone());
    let summary_bytes = b"declassified summary";
    let summary_hash = Sha256Digest::from_bytes(summary_bytes);
    env.register_segment_bytes("obj.summary", "1", summary_bytes.to_vec());

    let mut manifest = summary_manifest_for_declassification(
        summary_bytes,
        restricted_pol.policy_ref.clone(),
        local_pol.policy_ref.clone(),
    );
    let target = openai_target();
    let opts = ProviderRequestOptions::default();

    let retention_err = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)
        .err()
        .ok_or("expected retention conflict")?;
    assert_eq!(retention_err.reason_code(), ReasonCode::DataPolicyConflict);

    env.register_policy(local_pol.clone());
    assert_eq!(
        validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)
            .err()
            .ok_or("expected locality conflict without declassification")?
            .reason_code(),
        ReasonCode::DataPolicyConflict
    );

    let decl_ref = policy_ref("decl.summary", 1, b"decl-summary-v1");
    if let Some(seg) = manifest.segments.first_mut() {
        seg.declassification_ref = Some(decl_ref.clone());
    }
    let mut decision = DeclassificationDecision {
        decision_ref: decl_ref,
        authorized_by_human: false,
        principal_id: "model:auto".to_owned(),
        before_policy_refs: vec![local_pol.policy_ref],
        after_policy_ref: restricted_pol.policy_ref,
        target_content_digest: summary_hash,
        allowed_destinations: BTreeSet::from([OPENAI_PROFILE.to_owned()]),
        valid_until_ms: TimestampMs::new(NOW_MS.as_i64() + 60_000),
        revoked: false,
    };
    env.register_declassification(decision.clone());
    let auth_err = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)
        .err()
        .ok_or("expected DeclassificationAuthorityRequired")?;
    assert_eq!(
        auth_err.reason_code(),
        ReasonCode::DeclassificationAuthorityRequired
    );

    decision.authorized_by_human = true;
    decision.principal_id = "actor:human".to_owned();
    env.register_declassification(decision);
    let ok = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)?;
    assert_eq!(ok.items.len(), 1);
    Ok(())
}

// E1: Le dérivé ne peut relâcher local_retention ou provider_retention héritées, et une rétention
// fournisseur inconnue (None) sur cible ApprovedRemote est refusée si un plafond max existe.
#[test]
fn t_f012_010_rejects_inherited_retention_relaxation_and_unknown_remote_retention() -> TestResult {
    let anc_pol = ContextDataPolicy {
        policy_ref: policy_ref("policy.strict_ret", 1, b"strict-ret-v1"),
        locality: DataLocality::ApprovedRemote,
        allowed_destinations: AllowedDestinations::AnyApprovedRemote,
        acl_principals: BTreeSet::new(),
        local_retention: RetentionWindow {
            min_retention_ms: Some(1_000),
            max_retention_ms: Some(5_000),
        },
        provider_retention: RetentionWindow {
            min_retention_ms: None,
            max_retention_ms: Some(0),
        },
        revoked: false,
    };
    let relaxed_min = ContextDataPolicy {
        policy_ref: policy_ref("policy.rel_min", 1, b"rel-min-v1"),
        local_retention: RetentionWindow {
            min_retention_ms: None,
            max_retention_ms: Some(5_000),
        },
        ..anc_pol.clone()
    };
    let relaxed_max = ContextDataPolicy {
        policy_ref: policy_ref("policy.rel_max", 1, b"rel-max-v1"),
        local_retention: RetentionWindow {
            min_retention_ms: Some(1_000),
            max_retention_ms: None,
        },
        ..anc_pol.clone()
    };
    let relaxed_provider = ContextDataPolicy {
        policy_ref: policy_ref("policy.rel_prov", 1, b"rel-prov-v1"),
        provider_retention: RetentionWindow {
            min_retention_ms: None,
            max_retention_ms: Some(30_000),
        },
        ..anc_pol.clone()
    };

    let mut env = ContextResolutionEnv::strict_manifest_input();
    for pol in [&anc_pol, &relaxed_min, &relaxed_max, &relaxed_provider] {
        env.register_policy(pol.clone());
    }
    let summary_bytes = b"bounded summary";
    env.register_segment_bytes("obj.summary", "1", summary_bytes.to_vec());
    let target = openai_target();
    let opts = ProviderRequestOptions::default();

    for bad_pol in [relaxed_min, relaxed_max, relaxed_provider] {
        let manifest = summary_manifest_for_declassification(
            summary_bytes,
            bad_pol.policy_ref,
            anc_pol.policy_ref.clone(),
        );
        let err = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)
            .err()
            .ok_or("expected retention relaxation DataPolicyConflict")?;
        assert_eq!(err.reason_code(), ReasonCode::DataPolicyConflict);
    }

    let strict_manifest = summary_manifest_for_declassification(
        summary_bytes,
        anc_pol.policy_ref.clone(),
        anc_pol.policy_ref,
    );
    let mut unknown_ret_target = target;
    unknown_ret_target.provider_retention_ms = None;
    let unknown_err =
        validate_and_serialize_context_v2(&strict_manifest, &unknown_ret_target, &opts, &env, None)
            .err()
            .ok_or("expected unknown remote retention rejection")?;
    assert_eq!(unknown_err.reason_code(), ReasonCode::DataPolicyConflict);
    Ok(())
}

// E2: Une source directe dans `purged_or_revoked_sources` est refusée même si les octets sont
// fournis, et `reconstruct_explicit_context` n'écrase jamais un tombstone purgé/révoqué.
#[test]
fn t_f012_010_rejects_direct_purged_or_revoked_source_and_preserves_tombstone() -> TestResult {
    let mut env = base_env();
    env.register_segment_bytes("obj.instruction", "1", b"explicit instruction".to_vec());
    env.purged_or_revoked_sources
        .insert(("obj.instruction".to_owned(), "1".to_owned()));

    let manifest = valid_standalone_manifest();
    let target = openai_target();
    let opts = ProviderRequestOptions::default();
    let err = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)
        .err()
        .ok_or("expected direct purged source rejection")?;
    assert_eq!(err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let policy = public_policy().policy_ref;
    let items = vec![portable_history_item(
        0,
        "essential.instr",
        SegmentKind::Instruction,
        SegmentTrust::Control,
        "must stay purged",
        &policy,
    )];
    let triggers = vec!["trigger.user".to_owned()];
    let mut recon_env = base_env();
    recon_env.segment_contents.insert(
        ("obj.essential.instr".to_owned(), "1".to_owned()),
        StoredContent {
            bytes: Vec::new(),
            content_ref: None,
            purged: true,
            revoked: false,
        },
    );
    recon_env.register_segment_bytes("obj.essential.instr", "1", b"attempted resurrect".to_vec());
    let stored = recon_env
        .segment_contents
        .get(&("obj.essential.instr".to_owned(), "1".to_owned()))
        .ok_or("expected tombstone preserved")?;
    assert!(stored.purged);

    let recon_err = reconstruct_explicit_context(
        &build_input(&items, &target, &opts, None, None, &triggers),
        &recon_env,
    )
    .err()
    .ok_or("expected reconstruction failure on purged tombstone")?;
    assert_eq!(
        recon_err.reason_code(),
        ReasonCode::ContextLineageIncomplete
    );
    Ok(())
}

fn two_segment_derived_manifest(
    parent_status: ContextLineageStatus,
    child_claimed_policy: PolicyRef,
    child_claimed_hash: Sha256Digest,
) -> (ContextManifest, ContextResolutionEnv) {
    let policy = public_policy().policy_ref;
    let doc_bytes = b"parent document";
    let sum_bytes = b"derived summary";
    let mut env = base_env();
    env.register_segment_bytes("obj.parent", "1", doc_bytes.to_vec());
    env.register_segment_bytes("obj.child", "1", sum_bytes.to_vec());

    let mut parent = retained_source_segment(
        "seg.parent",
        SegmentKind::Document,
        "obj.parent",
        SegmentTrust::Document,
        doc_bytes,
        policy.clone(),
    );
    parent.selection = SegmentSelection::Excluded;
    parent.reason = Some("summarized".to_owned());
    parent.lineage.status = parent_status;

    let mut child = retained_source_segment(
        "seg.child",
        SegmentKind::Summary,
        "obj.child",
        SegmentTrust::Document,
        sum_bytes,
        policy,
    );
    child.lineage = SegmentLineage {
        kind: LineageKind::Derived,
        status: ContextLineageStatus::Complete,
        source_refs: vec![LineageSource {
            source_ref: "obj.parent".to_owned(),
            source_revision: Some("1".to_owned()),
            content_hash: Some(child_claimed_hash),
            data_policy_ref: Some(child_claimed_policy),
        }],
        producer_action_ref: Some(ActionId::from_u128(0xE100)),
    };

    let mut manifest = valid_standalone_manifest();
    manifest.segments = vec![parent, child];
    (manifest, env)
}

// E3 + T1: Contrôle de cohérence du parent intra-manifeste et refus des décisions de
// déclassification expirées, révoquées, hors destination ou sur autre digest.
#[test]
fn t_f012_010_rejects_divergent_parent_and_invalid_declassification_decisions() -> TestResult {
    let public_pol = public_policy().policy_ref;
    let other_pol = policy_ref("policy.other", 1, b"policy-other-v1");
    let doc_hash = Sha256Digest::from_bytes(b"parent document");
    let target = openai_target();
    let opts = ProviderRequestOptions::default();

    let (unknown_parent, env) =
        two_segment_derived_manifest(ContextLineageStatus::Unknown, public_pol.clone(), doc_hash);
    assert_eq!(
        validate_and_serialize_context_v2(&unknown_parent, &target, &opts, &env, None)
            .err()
            .ok_or("expected unknown parent lineage failure")?
            .reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    let (pol_mismatch, mut env) =
        two_segment_derived_manifest(ContextLineageStatus::Complete, other_pol.clone(), doc_hash);
    env.register_policy(ContextDataPolicy::public_approved_remote(other_pol));
    assert_eq!(
        validate_and_serialize_context_v2(&pol_mismatch, &target, &opts, &env, None)
            .err()
            .ok_or("expected parent policy divergence conflict")?
            .reason_code(),
        ReasonCode::DataPolicyConflict
    );

    let (hash_mismatch, env) = two_segment_derived_manifest(
        ContextLineageStatus::Complete,
        public_pol.clone(),
        Sha256Digest::from_bytes(b"wrong-parent-hash"),
    );
    assert_eq!(
        validate_and_serialize_context_v2(&hash_mismatch, &target, &opts, &env, None)
            .err()
            .ok_or("expected parent hash divergence")?
            .reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    let (mut dup_parent, env) =
        two_segment_derived_manifest(ContextLineageStatus::Complete, public_pol, doc_hash);
    if let Some(mut clone_seg) = dup_parent.segments.first().cloned() {
        clone_seg.id = "seg.parent.dup".to_owned();
        dup_parent.segments.push(clone_seg);
    }
    assert_eq!(
        validate_and_serialize_context_v2(&dup_parent, &target, &opts, &env, None)
            .err()
            .ok_or("expected duplicate source revision rejection")?
            .reason_code(),
        ReasonCode::ContextLineageIncomplete
    );

    assert_invalid_declassification_cases(&target, &opts)
}

fn assert_invalid_declassification_cases(
    target: &ContextValidationTarget,
    opts: &ProviderRequestOptions,
) -> TestResult {
    let local_pol = local_only_policy();
    let remote_pol = public_policy();
    let summary_bytes = b"declassified summary";
    let summary_hash = Sha256Digest::from_bytes(summary_bytes);
    let mut env = ContextResolutionEnv::strict_manifest_input();
    env.register_policy(local_pol.clone());
    env.register_policy(remote_pol.clone());
    env.register_segment_bytes("obj.summary", "1", summary_bytes.to_vec());

    let decl_ref = policy_ref("decl.bounds", 1, b"decl-bounds-v1");
    let mut manifest = summary_manifest_for_declassification(
        summary_bytes,
        remote_pol.policy_ref.clone(),
        local_pol.policy_ref.clone(),
    );
    if let Some(seg) = manifest.segments.first_mut() {
        seg.declassification_ref = Some(decl_ref.clone());
    }
    let valid_decl = DeclassificationDecision {
        decision_ref: decl_ref,
        authorized_by_human: true,
        principal_id: "actor:human".to_owned(),
        before_policy_refs: vec![local_pol.policy_ref],
        after_policy_ref: remote_pol.policy_ref,
        target_content_digest: summary_hash,
        allowed_destinations: BTreeSet::from([OPENAI_PROFILE.to_owned()]),
        valid_until_ms: TimestampMs::new(NOW_MS.as_i64() + 1_000),
        revoked: false,
    };

    let expired = DeclassificationDecision {
        valid_until_ms: TimestampMs::new(NOW_MS.as_i64() - 1),
        ..valid_decl.clone()
    };
    let revoked = DeclassificationDecision {
        revoked: true,
        ..valid_decl.clone()
    };
    let wrong_dest = DeclassificationDecision {
        allowed_destinations: BTreeSet::from(["other.provider.v1".to_owned()]),
        ..valid_decl.clone()
    };
    let wrong_digest = DeclassificationDecision {
        target_content_digest: Sha256Digest::from_bytes(b"different-segment"),
        ..valid_decl
    };

    for bad in [expired, revoked, wrong_dest, wrong_digest] {
        env.register_declassification(bad);
        let err = validate_and_serialize_context_v2(&manifest, target, opts, &env, None)
            .err()
            .ok_or("expected invalid declassification rejection")?;
        assert_eq!(err.reason_code(), ReasonCode::DataPolicyConflict);
    }
    Ok(())
}

// E4: Un contexte validé `LocalOnly` est refusé par les transports HTTPS distants, et un bloc
// `provider_opaque` Anthropic ne peut jamais être émis dans un corps OpenAI (ni l'inverse).
#[test]
fn t_f012_010_enforces_target_locality_and_dialect_isolation_on_validated_context() -> TestResult {
    let mut env = base_env();
    env.register_segment_bytes("obj.instruction", "1", b"local instruction".to_vec());
    let local_pol = local_only_policy().policy_ref;
    let mut local_manifest = valid_standalone_manifest();
    if let Some(seg) = local_manifest.segments.first_mut() {
        seg.content_hash = Some(Sha256Digest::from_bytes(b"local instruction"));
        seg.size_bytes = Some(17);
        seg.effective_data_policy_ref = Some(local_pol);
    }
    let mut local_target = openai_target();
    local_target.target_locality = DataLocality::LocalOnly;
    let opts = ProviderRequestOptions::default();
    let local_ctx =
        validate_and_serialize_context_v2(&local_manifest, &local_target, &opts, &env, None)?;
    assert_eq!(local_ctx.target_locality(), DataLocality::LocalOnly);

    let secret = SecretRef::new("fixture-secret")?;
    let resp_err = FrozenRequest::from_explicit_context(
        "https://localhost:443/v1/responses",
        "gpt-6.1-sol",
        &local_ctx,
        &opts,
        openai_profile()?,
        secret.clone(),
    )
    .err()
    .ok_or("expected LocalOnly rejection in FrozenRequest")?;
    assert!(matches!(
        resp_err,
        TransportError::ContextV2(ContextV2Error::DataPolicyConflict { .. })
    ));

    let (mut anth_manifest, mut anth_env, dep_id, dep_digest) = setup_opaque_fixture();
    anth_manifest.model_profile_ref = ANTHROPIC_PROFILE.to_owned();
    anth_manifest.provider_profile_ref = ANTHROPIC_PROFILE.to_owned();
    anth_manifest.model_id = "claude-fable-5-2".to_owned();
    if let Some(opaque) = anth_manifest.segments.get_mut(2)
        && let Some(meta) = &mut opaque.opaque_metadata
    {
        meta.provider_profile_ref = ANTHROPIC_PROFILE.to_owned();
        meta.dialect_ref = ANTHROPIC_DIALECT.to_owned();
    }
    anth_env.register_manifest_state(RecordedManifestState::intact(dep_id, dep_digest));
    let anth_ctx = validate_and_serialize_context_v2(
        &anth_manifest,
        &anthropic_target(),
        &opts,
        &anth_env,
        None,
    )?;
    assert_eq!(anth_ctx.target_dialect_ref(), ANTHROPIC_DIALECT);

    let cross_body_err = anth_ctx
        .to_openai_responses_body("claude-fable-5-2", &opts)
        .err()
        .ok_or("expected Anthropic opaque rejection in OpenAI serializer")?;
    assert_eq!(cross_body_err.reason_code(), ReasonCode::DataPolicyConflict);

    let local_msg_err = MessagesRequest::from_explicit_context(
        "https://localhost:443/v1/messages",
        "claude-fable-5-2",
        &local_ctx,
        &opts,
        openai_profile()?,
        secret,
    )
    .err()
    .ok_or("expected LocalOnly rejection in MessagesRequest")?;
    assert!(matches!(
        local_msg_err,
        TransportError::ContextV2(ContextV2Error::DataPolicyConflict { .. })
    ));
    Ok(())
}

// E5: Un antécédent `Accessible` invalide le bloc `provider_opaque`, et une exclusion multi-sauts
// retire automatiquement le bloc opaque non essentiel lors de la reconstruction durable.
#[test]
fn t_f012_010_opaque_rejects_accessible_ancestor_and_drops_multihop_excluded() -> TestResult {
    let (mut manifest, env, _, _) = setup_opaque_fixture();
    if let Some(user_seg) = manifest.segments.get_mut(1) {
        user_seg.selection = SegmentSelection::Accessible;
    }
    let target = openai_target();
    let opts = ProviderRequestOptions::default();
    let acc_err = validate_and_serialize_context_v2(&manifest, &target, &opts, &env, None)
        .err()
        .ok_or("expected Accessible antecedent rejection on provider_opaque")?;
    assert_eq!(acc_err.reason_code(), ReasonCode::ContextLineageIncomplete);

    let policy = public_policy().policy_ref;
    let dep_id = ManifestId::from_u128(0xE500);
    let dep_digest = Sha256Digest::from_bytes(b"e5-dep");
    let mut recon_env = base_env();
    recon_env.register_manifest_state(RecordedManifestState::intact(dep_id, dep_digest));

    let instr = portable_history_item(
        0,
        "instr",
        SegmentKind::Instruction,
        SegmentTrust::Control,
        "System prompt.",
        &policy,
    );
    let mut doc_b = portable_history_item(
        1,
        "doc_b",
        SegmentKind::Document,
        SegmentTrust::Document,
        "Intermediate portable doc.",
        &policy,
    );
    doc_b.lineage = SegmentLineage {
        kind: LineageKind::Derived,
        status: ContextLineageStatus::Complete,
        source_refs: vec![LineageSource {
            source_ref: "obj.doc_a".to_owned(),
            source_revision: Some("1".to_owned()),
            content_hash: Some(Sha256Digest::from_bytes(b"Root excluded doc.")),
            data_policy_ref: Some(policy.clone()),
        }],
        producer_action_ref: Some(ActionId::from_u128(0xE501)),
    };
    let mut opaque_c = make_opaque_history_item(2, "opaque_c", dep_id, dep_digest, &policy, false);
    opaque_c.lineage.source_refs = vec![LineageSource {
        source_ref: "obj.doc_b".to_owned(),
        source_revision: Some("1".to_owned()),
        content_hash: Some(Sha256Digest::from_bytes(b"Intermediate portable doc.")),
        data_policy_ref: Some(policy.clone()),
    }];
    let mut doc_a = portable_history_item(
        10,
        "doc_a",
        SegmentKind::Document,
        SegmentTrust::Document,
        "Root excluded doc.",
        &policy,
    );
    doc_a.essential = false;
    doc_a.pre_excluded_reason = Some("excluded_after_review".to_owned());

    let triggers = vec!["trigger.multihop".to_owned()];
    let items = vec![
        instr.clone(),
        doc_b.clone(),
        opaque_c.clone(),
        doc_a.clone(),
    ];
    let rebuilt = reconstruct_explicit_context(
        &build_input(&items, &target, &opts, None, None, &triggers),
        &recon_env,
    )?;
    assert_eq!(rebuilt.items.len(), 2);
    assert_eq!(rebuilt.exclusions.len(), 2);
    assert!(
        rebuilt
            .items
            .iter()
            .all(|item| item.kind != SegmentKind::ProviderOpaque)
    );

    let mut essential_opaque = opaque_c;
    essential_opaque.essential = true;
    let blocking_items = vec![instr, doc_b, essential_opaque, doc_a];
    let ess_err = reconstruct_explicit_context(
        &build_input(&blocking_items, &target, &opts, None, None, &triggers),
        &recon_env,
    )
    .err()
    .ok_or("expected essential multi-hop opaque rejection")?;
    assert_eq!(ess_err.reason_code(), ReasonCode::ContextLineageIncomplete);
    Ok(())
}

fn build_diamond_dag_manifest(
    levels: u32,
    env: &mut ContextResolutionEnv,
    policy: &PolicyRef,
) -> ContextManifest {
    let bytes = b"n";
    let hash = Sha256Digest::from_bytes(bytes);
    env.register_segment_bytes("dag.root", "1", bytes.to_vec());

    let mut segments = vec![retained_source_segment(
        "dag.root",
        SegmentKind::Document,
        "dag.root",
        SegmentTrust::Document,
        bytes,
        policy.clone(),
    )];
    for level in 1_u32..=levels {
        let parents = if level == 1 {
            vec!["dag.root".to_owned()]
        } else {
            vec![
                format!("dag.a_{}", level - 1),
                format!("dag.b_{}", level - 1),
            ]
        };
        for branch in ["a", "b"] {
            let src = format!("dag.{branch}_{level}");
            env.register_segment_bytes(&src, "1", bytes.to_vec());
            let mut seg = retained_source_segment(
                &src,
                SegmentKind::Document,
                &src,
                SegmentTrust::Document,
                bytes,
                policy.clone(),
            );
            seg.lineage = SegmentLineage {
                kind: LineageKind::Derived,
                status: ContextLineageStatus::Complete,
                source_refs: parents
                    .iter()
                    .map(|parent| LineageSource {
                        source_ref: parent.clone(),
                        source_revision: Some("1".to_owned()),
                        content_hash: Some(hash),
                        data_policy_ref: Some(policy.clone()),
                    })
                    .collect(),
                producer_action_ref: Some(ActionId::from_u128(u128::from(level) * 10)),
            };
            segments.push(seg);
        }
    }

    let mut dag_manifest = valid_standalone_manifest();
    dag_manifest.segments = segments;
    dag_manifest
}

// B3 + B4: DAG en diamant à 30 niveaux validé en temps linéaire, et plafonds JSON appliqués avant
// toute allocation massive.
#[test]
fn t_f012_010_validates_diamond_dag_linearly_and_bounds_huge_json_allocations() -> TestResult {
    let policy = public_policy().policy_ref;
    let mut env = base_env();
    let dag_manifest = build_diamond_dag_manifest(30, &mut env, &policy);
    let target = openai_target();
    let opts = ProviderRequestOptions::default();
    let ok = validate_and_serialize_context_v2(&dag_manifest, &target, &opts, &env, None)?;
    assert_eq!(ok.items.len(), 61);

    let too_big_json = format!(
        "{{\"extra\":\"{}\"}}",
        "a".repeat(MAX_OPTIONS_JSON_BYTES.saturating_add(16))
    );
    assert!(matches!(
        ProviderRequestOptions::from_json_str(&too_big_json),
        Err(ContextV2Error::InvalidManifest { .. })
    ));

    let too_many_exts: BTreeMap<String, Value> = (0..=MAX_PROVIDER_EXTENSIONS)
        .map(|idx| (format!("ext_{idx}"), json!(idx)))
        .collect();
    let ext_opts = ProviderRequestOptions {
        provider_extensions: too_many_exts,
        ..ProviderRequestOptions::default()
    };
    assert!(matches!(
        validate_provider_request_options(&ext_opts),
        Err(ContextV2Error::InvalidManifest { .. })
    ));

    let flat_arr_opts = ProviderRequestOptions {
        provider_extensions: BTreeMap::from([("huge".to_owned(), json!(vec![1_u32; 20_000]))]),
        ..ProviderRequestOptions::default()
    };
    assert!(matches!(
        validate_provider_request_options(&flat_arr_opts),
        Err(ContextV2Error::InvalidManifest { .. })
    ));

    let mut huge_manifest = serde_json::to_value(valid_standalone_manifest())?;
    if let Some(obj) = huge_manifest.as_object_mut() {
        obj.insert(
            "segments".to_owned(),
            Value::Array(vec![Value::Null; MAX_MANIFEST_SEGMENTS.saturating_add(1)]),
        );
    }
    assert!(matches!(
        ContextManifest::from_json_value(&huge_manifest),
        Err(ContextV2Error::InvalidManifest { .. })
    ));
    Ok(())
}
