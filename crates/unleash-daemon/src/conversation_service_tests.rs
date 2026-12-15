// SPDX-License-Identifier: Apache-2.0
//! Actual common scheduler decisions for chat, without starting an HTTP exchange.
use crate::admission_fixture::probe_bench::generation as profile;
use unleash_domain::{CommandId, RequestId};
use unleash_protocol::ConversationAssistantRequest;
use unleash_store::conversations::{
    ConversationSubjectKind, MessageAudience, SendHumanMessageRequest,
};
use unleash_store::{StoreConfig, UnleashStore};
use uuid::Uuid;
fn setup() -> (UnleashStore, tempfile::TempDir) {
    setup_with_clock(Some(std::sync::Arc::new(
        unleash_testkit::ManualClock::new(1_800_000_000_000),
    )))
}
fn setup_with_clock(
    clock: Option<std::sync::Arc<unleash_testkit::ManualClock>>,
) -> (UnleashStore, tempfile::TempDir) {
    let dir = unleash_testkit::local_test_dir("chat-common-admission").unwrap();
    let mut config = StoreConfig::new(dir.path());
    if let Some(clock) = clock {
        config.clock = clock;
    }
    let store = UnleashStore::open(config).unwrap();
    store
        .configure_execution_pool(unleash_store::ExecutionPoolParams::default())
        .unwrap();
    store
        .register_principal("user:profile", "user", "user:profile")
        .unwrap();
    let mut prepared = profile::prepare(&store, 1, None, "model");
    let mut value = serde_json::to_value(&prepared.configuration.payload).unwrap();
    *value
        .get_mut("limits")
        .expect("profile limits")
        .get_mut("max_inflight")
        .expect("profile max_inflight") = serde_json::json!(50);
    prepared.configuration.payload = serde_json::from_value(value).unwrap();
    prepared.content_object_hash = profile::publish(&store, &prepared.configuration);
    store
        .commit_command(profile::request(&store, prepared, 100))
        .unwrap();
    (store, dir)
}
fn queued(store: &UnleashStore, id: u128) -> Uuid {
    queued_on_server(store, id, id)
}
fn queued_on_server(store: &UnleashStore, id: u128, server: u128) -> Uuid {
    let req = SendHumanMessageRequest {
        actor_id: profile::actor(),
        command_id: CommandId::from_u128(id),
        request_id: RequestId::from_u128(id),
        authority_generation: store.daemon_state().unwrap().authority_generation,
        conversation_id: Some(Uuid::from_u128(id)),
        project_id: None,
        mission_id: None,
        subject_kind: ConversationSubjectKind::Global,
        subject_id: "global".into(),
        title: None,
        sender_principal_id: "user:profile".into(),
        recipient_agent_id: None,
        audience: MessageAudience::Project,
        body_text: "bounded".into(),
        attachments: vec![],
        visible_to_n2: true,
        needs_processing: false,
        scheduled_invocation_id: None,
    };
    let assistant:ConversationAssistantRequest=serde_json::from_value(serde_json::json!({"profile_id":profile::PROFILE,"profile_version":1,"model_policy":"allowed_bounded"})).unwrap();
    store
        .send_human_message_with_assistant(
            req,
            assistant,
            unleash_store::decisions::active_progress_policy(),
        )
        .unwrap();
    let turn = store
        .queued_conversation_turns()
        .unwrap()
        .into_iter()
        .find(|turn| {
            store
                .conversation_turn_context(*turn)
                .unwrap()
                .0
                .conversation_id
                == Uuid::from_u128(id)
        })
        .unwrap();
    // Synthetic OS identities isolate the global pool oracle from the local server cap.
    let key = unleash_protocol::canonical_sha256(&format!("fixture-server-{server}"))
        .unwrap()
        .to_string();
    store
        .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE conversation_turns SET local_server_key=?2 WHERE turn_id=?1",
                rusqlite::params![turn.to_string(), key],
            )?;
            Ok(())
        })
        .unwrap();
    turn
}
fn admit(
    store: &UnleashStore,
    turn: Uuid,
) -> Option<unleash_store::conversation_turns::AdmittedConversationTurn> {
    store
        .admit_conversation_turn(turn, |snapshot, unit, budgets| {
            let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
            inputs.budgets.insert(unit, budgets);
            crate::execution_scheduler::decision_for_executor(snapshot, &mut inputs, |selected| {
                selected == unit
            })
        })
        .unwrap()
        .0
}
#[test]
fn t_chat_common_pool_never_admits_sixth_and_predispatch_release_is_atomic() {
    let (store, _dir) = setup();
    let mut active = Vec::new();
    for id in 200..205 {
        let turn = queued(&store, id);
        active.push(admit(&store, turn).expect("first five fit"));
    }
    let sixth = queued(&store, 205);
    assert!(admit(&store, sixth).is_none(), "no hidden chat capacity");
    let pool = store.global_execution_pool_id().unwrap();
    assert_eq!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .pool
            .current_occupation,
        5
    );
    store
        .finish_conversation_turn(
            active.first().expect("five admitted turns").turn_id,
            "certain_no_dispatch".into(),
        )
        .unwrap();
    assert_eq!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .pool
            .current_occupation,
        4
    );
    assert!(admit(&store, sixth).is_some());
    assert_eq!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .pool
            .current_occupation,
        5
    );
    store
        .read_snapshot(|db, _| {
            let dispatches: i64 =
                db.query_row("SELECT count(*) FROM broker_dispatches", [], |r| r.get(0))?;
            assert_eq!(dispatches, 0);
            Ok(())
        })
        .unwrap();
    store.shutdown().unwrap();
}
#[test]
fn t_chat_restart_classifies_queued_without_retry_or_capacity() {
    let (store, _dir) = setup();
    let turn = queued(&store, 300);
    store.recover_conversation_turns().unwrap();
    assert!(store.queued_conversation_turns().unwrap().is_empty());
    assert!(store.conversation_turn_cancelled(turn).unwrap());
    let pool = store.global_execution_pool_id().unwrap();
    assert_eq!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .pool
            .current_occupation,
        0
    );
    store.shutdown().unwrap();
}

#[test]
fn t_chat_local_server_excludes_alias_and_preserves_unknown_occupation() {
    let (store, _dir) = setup();
    let first = queued(&store, 400);
    let admitted = admit(&store, first).unwrap();
    let alias = queued_on_server(&store, 401, 400);
    let blocked = store.admit_conversation_turn(alias, |snapshot, unit, budgets| {
        let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
        inputs.budgets.insert(unit, budgets);
        crate::execution_scheduler::decision_for_executor(snapshot, &mut inputs, |selected| {
            selected == unit
        })
    });
    assert!(matches!(
        blocked,
        Err(unleash_store::StoreError::CapacityBlocked(_))
    ));
    // An uncertain external effect retains the same reservation; the turn's presentation state
    // must not be used as evidence that the physical server is available.
    store
        .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE conversation_turns SET state='outcome_unknown' WHERE turn_id=?1",
                [first.to_string()],
            )?;
            tx.execute(
                "UPDATE capacity_reservations SET state='reconciling' WHERE reservation_id=?1",
                [admitted.admission.reservation_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let blocked = store.admit_conversation_turn(alias, |snapshot, unit, budgets| {
        let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
        inputs.budgets.insert(unit, budgets);
        crate::execution_scheduler::decision_for_executor(snapshot, &mut inputs, |selected| {
            selected == unit
        })
    });
    assert!(matches!(
        blocked,
        Err(unleash_store::StoreError::CapacityBlocked(_))
    ));
    store.shutdown().unwrap();
}

#[test]
fn t_chat_profile_queue_timeout_prevents_late_admission_without_effect() {
    let clock = std::sync::Arc::new(unleash_testkit::ManualClock::new(1_800_000_000_000));
    let (store, _dir) = setup_with_clock(Some(std::sync::Arc::clone(&clock)));
    for id in 500..505 {
        let turn = queued(&store, id);
        assert!(admit(&store, turn).is_some());
    }
    let waiting = queued(&store, 505);
    clock.advance(std::time::Duration::from_millis(999));
    assert!(admit(&store, waiting).is_none());
    clock.advance(std::time::Duration::from_millis(1));
    let result = store.admit_conversation_turn(waiting, |snapshot, unit, budgets| {
        let mut inputs = crate::execution_scheduler::ExecutionSchedulingInputs::default();
        inputs.budgets.insert(unit, budgets);
        crate::execution_scheduler::decision_for_executor(snapshot, &mut inputs, |selected| {
            selected == unit
        })
    });
    assert!(matches!(
        result,
        Err(unleash_store::StoreError::InvalidArgument { message, .. })
            if message == "conversation_queue_timeout"
    ));
    store
        .finish_conversation_turn(waiting, "conversation_queue_timeout".into())
        .unwrap();
    let detail = store
        .get_conversation(unleash_store::conversations::GetConversationQuery {
            conversation_id: Uuid::from_u128(505),
            limit: None,
            offset: None,
        })
        .unwrap()
        .value;
    assert_eq!(detail.assistant_turns.len(), 1);
    let expired = detail.assistant_turns.first().expect("one expired turn");
    assert_eq!(
        expired.state,
        unleash_protocol::ConversationTurnState::Failed
    );
    assert_eq!(
        expired.reason.as_deref(),
        Some("conversation_queue_timeout")
    );
    assert!(expired.attempt_id.is_none());
    assert!(expired.response_message_id.is_none());
    assert_eq!(detail.messages.len(), 1);
    assert_eq!(
        store
            .execution_admission_snapshot(store.global_execution_pool_id().unwrap())
            .unwrap()
            .pool
            .current_occupation,
        5
    );
    store.shutdown().unwrap();
}

#[test]
fn t_chat_truncated_output_projects_its_known_reason_without_a_fake_answer() {
    let (store, _dir) = setup();
    let turn = queued(&store, 600);
    let admitted = admit(&store, turn).unwrap();
    // Typed synthetic terminal facts isolate the public finish/read projection.
    // These are not an OS attestation, a network execution or an authorization test.
    let observation = unleash_store::conversation_turns::ConversationResponseObservation {
        text: String::new(),
        terminal: "truncated".into(),
        reported_model: Some(admitted.context.profile.payload.model().into()),
        observed_locality: unleash_domain::DataLocality::LocalOnly,
        input_tokens: Some(407),
        output_tokens: Some(64),
        outcome_digest: unleash_domain::Sha256Digest::from_bytes(b"synthetic-truncated-outcome"),
        dispatch_id: unleash_domain::DispatchId::from_u128(601),
        observed_at_ms: store.config().clock.now_ms(),
    };
    let encoded = serde_json::to_string(&observation).unwrap();
    let action = admitted.context.action_id;
    store
        .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE actions SET state='observed_success' WHERE action_id=?1",
                [action.to_string()],
            )?;
            tx.execute(
                "UPDATE conversation_turns SET output_json=?2 WHERE turn_id=?1",
                rusqlite::params![turn.to_string(), encoded],
            )?;
            Ok(())
        })
        .unwrap();
    store
        .finish_conversation_turn(turn, "conversation_finished".into())
        .unwrap();
    let detail = store
        .get_conversation(unleash_store::conversations::GetConversationQuery {
            conversation_id: Uuid::from_u128(600),
            limit: None,
            offset: None,
        })
        .unwrap()
        .value;
    assert_eq!(detail.assistant_turns.len(), 1);
    let terminal = detail.assistant_turns.first().expect("one truncated turn");
    assert_eq!(
        terminal.state,
        unleash_protocol::ConversationTurnState::Failed
    );
    assert_eq!(
        terminal.reason.as_deref(),
        Some("conversation_output_truncated")
    );
    assert_eq!(terminal.output_tokens, Some(64));
    assert!(terminal.response_message_id.is_none());
    assert_eq!(
        detail.messages.len(),
        1,
        "no native partial text was supplied"
    );
    assert_eq!(
        store
            .execution_admission_snapshot(store.global_execution_pool_id().unwrap())
            .unwrap()
            .pool
            .current_occupation,
        0
    );
    store.shutdown().unwrap();
}

fn first_assistant_turn(
    store: &unleash_store::UnleashStore,
    conv_id: u128,
) -> (unleash_protocol::ConversationTurnState, Option<String>) {
    let turn = store
        .get_conversation(unleash_store::conversations::GetConversationQuery {
            conversation_id: Uuid::from_u128(conv_id),
            limit: None,
            offset: None,
        })
        .unwrap()
        .value
        .assistant_turns
        .into_iter()
        .next()
        .expect("assistant turn present");
    (turn.state, turn.reason)
}

fn mark_dispatched_without_observation(
    store: &unleash_store::UnleashStore,
    admitted: &unleash_store::conversation_turns::AdmittedConversationTurn,
    seed: u128,
) {
    let act_id = admitted.context.action_id.to_string();
    let auth_gen = admitted.context.authority_generation.to_string();
    let eval_id = unleash_domain::AuthorizationEvaluationId::from_u128(seed + 2).to_string();
    let dispatch_id = unleash_domain::DispatchId::from_u128(seed + 1).to_string();
    store
        .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, _| {
            let zero_digest =
                "sha256:0000000000000000000000000000000000000000000000000000000000000000";
            tx.execute(
                "INSERT INTO broker_intents(action_id,intent_digest,intent_json,created_at_ms) VALUES(?1,?2,'{}',1)",
                rusqlite::params![act_id, zero_digest],
            )?;
            tx.execute(
                "INSERT INTO broker_evaluations(evaluation_id,action_id,ordinal,policy_snapshot_json,policy_snapshot_hash,state) VALUES(?1,?2,1,'{}',?3,'authorized')",
                rusqlite::params![eval_id, act_id, zero_digest],
            )?;
            tx.execute(
                "INSERT INTO action_dispatches(dispatch_id,action_id,ordinal,adapter_id,request_hash,started_at_ms,transport_state) VALUES(?1,?2,1,'fixture',?3,1,'dispatch_committed')",
                rusqlite::params![dispatch_id, act_id, zero_digest],
            )?;
            tx.execute(
                "INSERT INTO broker_dispatches(dispatch_id,action_id,evaluation_id,decision_json,authority_generation,daemon_epoch,fence) VALUES(?1,?2,?3,'{}',?4,1,1)",
                rusqlite::params![dispatch_id, act_id, eval_id, auth_gen],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn t_func_03_failed_unknown_and_refusal_turns_never_persist_conversation_finished() {
    let (store, _dir) = setup();

    // 1. Model refusal observed with observed_success -> must map to `conversation_model_refusal`.
    let turn_refusal = queued(&store, 700);
    let admitted_refusal = admit(&store, turn_refusal).unwrap();
    let obs_refusal = unleash_store::conversation_turns::ConversationResponseObservation {
        text: String::new(),
        terminal: "refusal".into(),
        reported_model: Some(admitted_refusal.context.profile.payload.model().into()),
        observed_locality: unleash_domain::DataLocality::ApprovedRemote,
        input_tokens: Some(12),
        output_tokens: Some(4),
        outcome_digest: unleash_domain::Sha256Digest::from_bytes(b"synthetic-refusal"),
        dispatch_id: unleash_domain::DispatchId::from_u128(701),
        observed_at_ms: store.config().clock.now_ms(),
    };
    let encoded_refusal = serde_json::to_string(&obs_refusal).unwrap();
    let act_refusal = admitted_refusal.context.action_id;
    store
        .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE actions SET state='observed_success' WHERE action_id=?1",
                [act_refusal.to_string()],
            )?;
            tx.execute(
                "UPDATE conversation_turns SET output_json=?2 WHERE turn_id=?1",
                rusqlite::params![turn_refusal.to_string(), encoded_refusal],
            )?;
            Ok(())
        })
        .unwrap();
    store
        .finish_conversation_turn(turn_refusal, "conversation_finished".into())
        .unwrap();
    assert_eq!(
        first_assistant_turn(&store, 700).1.as_deref(),
        Some("conversation_model_refusal")
    );

    // 2. Dispatched turn whose action stayed unknown -> must NEVER record `"conversation_finished"`.
    let turn_unknown = queued(&store, 710);
    let admitted_unknown = admit(&store, turn_unknown).unwrap();
    mark_dispatched_without_observation(&store, &admitted_unknown, 710);
    store
        .finish_conversation_turn(turn_unknown, "conversation_finished".into())
        .unwrap();
    let (unknown_state, unknown_reason) = first_assistant_turn(&store, 710);
    assert_eq!(
        unknown_state,
        unleash_protocol::ConversationTurnState::OutcomeUnknown
    );
    assert_ne!(
        unknown_reason.as_deref(),
        Some("conversation_finished"),
        "F-FUNC-03 : un tour outcome_unknown ne doit jamais persister 'conversation_finished'"
    );
    assert_eq!(
        unknown_reason.as_deref(),
        Some("conversation_outcome_unknown")
    );

    // 3. Undispatched failed turn given generic "conversation_finished" -> explicit failure reason.
    let turn_failed = queued(&store, 720);
    let _admitted_failed = admit(&store, turn_failed).unwrap();
    store
        .finish_conversation_turn(turn_failed, "conversation_finished".into())
        .unwrap();
    let (failed_state, failed_reason) = first_assistant_turn(&store, 720);
    assert_eq!(
        failed_state,
        unleash_protocol::ConversationTurnState::Failed
    );
    assert_eq!(
        failed_reason.as_deref(),
        Some("conversation_execution_failed")
    );

    store.shutdown().unwrap();
}

#[test]
fn t_func_03_classify_local_and_remote_execution_returns_closed_failure_reasons() {
    use unleash_action_broker::{ActionBrokerError, ActionReceipt, GuardDecisionRef};
    use unleash_domain::{
        ActionId, ActionState, AuthorizationEvaluationId, DispatchId, TimestampMs,
    };
    use unleash_model_router::conversation_transport::ConversationExecution;
    use unleash_model_router::ollama_transport::OllamaChatExecution;

    let sample_receipt = |state: ActionState| ActionReceipt {
        evaluation_id: AuthorizationEvaluationId::from_u128(1),
        action_id: ActionId::from_u128(2),
        dispatch_id: DispatchId::from_u128(3),
        decision_ref: GuardDecisionRef::new("policy.local").unwrap(),
        state,
        output_digest: None,
        enforcement_refs: vec![],
        remote_audit_ref: None,
        remote_audit_unavailable: false,
        observed_at_ms: TimestampMs::new(1_800_000_000_000),
    };

    // Local ObservedFailure -> conversation_local_provider_failed (never Ok(()))
    let local_fail = OllamaChatExecution {
        receipt: Ok(sample_receipt(ActionState::ObservedFailure)),
        result: None,
    };
    let err = super::classify_local_execution(&local_fail).unwrap_err();
    assert!(
        err.to_string()
            .contains("conversation_local_provider_failed")
    );

    // Local OutcomeUnknown -> conversation_local_outcome_unknown
    let local_unk = OllamaChatExecution {
        receipt: Err(ActionBrokerError::OutcomeUnknown {
            action_id: ActionId::from_u128(2),
            reason: "stream_cut".into(),
        }),
        result: None,
    };
    let err = super::classify_local_execution(&local_unk).unwrap_err();
    assert!(
        err.to_string()
            .contains("conversation_local_outcome_unknown")
    );

    // Remote rate_limited -> conversation_rate_limited
    let remote_rl = ConversationExecution {
        receipt: Ok(sample_receipt(ActionState::ObservedFailure)),
        result: None,
        refusal: None,
        rate_limited: Some(unleash_model_router::transport::RateLimited {
            action_id: ActionId::from_u128(2),
            dispatch_id: DispatchId::from_u128(3),
            retry_after: unleash_model_router::transport::RetryAfter::Seconds(5),
        }),
    };
    let err = super::classify_remote_execution(&remote_rl).unwrap_err();
    assert!(err.to_string().contains("conversation_rate_limited"));

    // Remote refusal -> canonical closed provider refusal reason
    let remote_refusal = ConversationExecution {
        receipt: Ok(sample_receipt(ActionState::ObservedFailure)),
        result: None,
        refusal: Some(unleash_model_router::provider_answer::RefusedByProvider {
            action_id: ActionId::from_u128(2),
            dispatch_id: DispatchId::from_u128(3),
            status: 404,
            refusal: unleash_model_router::provider_answer::ProviderRefusal::ModelUnavailable,
        }),
        rate_limited: None,
    };
    let err = super::classify_remote_execution(&remote_refusal).unwrap_err();
    assert!(err.to_string().contains("provider_model_unavailable"));
}

fn remote_profile_payload(
    provider_kind: &str,
    dialect_kind: &str,
    endpoint: &str,
    model: &str,
    auth: &serde_json::Value,
    tls: Option<serde_json::Value>,
) -> unleash_protocol::SetProviderProfilePayload {
    let mut body = serde_json::json!({
        "provider_kind": provider_kind,
        "dialect": {"kind": dialect_kind, "version": 1},
        "endpoint": endpoint,
        "model": model,
        "locality": "approved_remote",
        "server_management": "user_managed",
        "auth": auth,
        "limits": {
            "max_inflight": 4,
            "connect_timeout_ms": 2_000,
            "queue_timeout_ms": 5_000,
            "load_timeout_ms": 5_000,
            "first_token_timeout_ms": 5_000,
            "generation_timeout_ms": 15_000
        },
        "declared_capabilities": ["chat"],
        "pricing": {
            "kind": "user_declared",
            "entry": {
                "currency": "USD",
                "input_micros_per_million": 150_000,
                "cached_input_micros_per_million": null,
                "cache_write_micros_per_million": null,
                "output_micros_per_million": 600_000,
                "observed_at_ms": 1_800_000_000_000_u64,
                "valid_until_ms": 1_900_000_000_000_u64,
                "source_url": null
            },
            "stale_policy": "warn"
        }
    });
    if let Some(tls_val) = tls
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("tls".into(), tls_val);
    }
    serde_json::from_value(body).unwrap()
}

#[test]
fn t_func_02_prepare_remote_request_supports_gemini_openrouter_and_custom_header_tls() {
    use unleash_model_router::conversation_transport::{
        ConversationHistory, ConversationLimits, ConversationMessage, ConversationRole,
    };
    use unleash_model_router::transport::ProfileRef;

    let history = ConversationHistory::new(vec![ConversationMessage {
        role: ConversationRole::User,
        content: "Bonjour Unleash".into(),
    }])
    .unwrap();
    let limits = ConversationLimits {
        connect_ms: 2_000,
        total_ms: 15_000,
        load_ms: 2_000,
        first_token_ms: 5_000,
        generation_ms: 10_000,
        output_tokens: 256,
    };
    let profile_ref = || {
        ProfileRef::new(
            "00000000-0000-4000-8000-000000000901",
            1,
            unleash_domain::Sha256Digest::from_bytes(b"profile"),
        )
        .unwrap()
    };

    // 1. Google Gemini Native
    let gemini_payload = remote_profile_payload(
        "google_gemini",
        "google_gemini_native",
        "https://generativelanguage.googleapis.com",
        "gemini-2.5-flash",
        &serde_json::json!({"kind": "secret_ref", "secret_ref": "sec:gemini-key"}),
        None,
    );
    let req_gemini =
        super::prepare_remote_request(&gemini_payload, profile_ref(), &history, limits)
            .expect("F-FUNC-02: Google Gemini native conversation must prepare cleanly");
    assert_eq!(req_gemini.verb(), "model.conversation.remote");
    assert!(req_gemini.digest().is_ok());

    // 2. OpenRouter prefixed `/api/v1/chat/completions`
    let openrouter_payload = remote_profile_payload(
        "openrouter",
        "openai_chat_completions",
        "https://openrouter.ai/api/v1",
        "google/gemini-2.5-flash",
        &serde_json::json!({"kind": "secret_ref", "secret_ref": "sec:openrouter-key"}),
        None,
    );
    let req_openrouter =
        super::prepare_remote_request(&openrouter_payload, profile_ref(), &history, limits)
            .expect("F-FUNC-02: OpenRouter /api/v1/chat/completions must prepare cleanly");
    assert!(req_openrouter.digest().is_ok());

    // 3. Self-hosted gateway with CustomHeader + private CA PEM TLS
    let self_hosted_payload = remote_profile_payload(
        "vllm",
        "openai_chat_completions",
        "https://llm.corp.internal/gateway/v1",
        "qwen2.5-coder-32b",
        &serde_json::json!({
            "kind": "custom_header",
            "header_name": "x-gateway-api-key",
            "secret_ref": "sec:vllm-gw"
        }),
        Some(serde_json::json!({"ca_cert_file": "/etc/ssl/certs/corp-ca.pem"})),
    );
    let req_gw =
        super::prepare_remote_request(&self_hosted_payload, profile_ref(), &history, limits)
            .expect("F-FUNC-02: self-hosted CustomHeader + TLS must prepare cleanly");
    assert!(req_gw.digest().is_ok());
}

#[test]
fn opus_191_prepare_remote_request_binds_self_hosted_private_to_private_network() {
    use unleash_model_router::conversation_transport::{
        ConversationHistory, ConversationLimits, ConversationMessage, ConversationRole,
    };
    use unleash_model_router::transport::ProfileRef;

    let history = ConversationHistory::new(vec![ConversationMessage {
        role: ConversationRole::User,
        content: "Bonjour".into(),
    }])
    .unwrap();
    let limits = ConversationLimits {
        connect_ms: 2_000,
        total_ms: 15_000,
        load_ms: 2_000,
        first_token_ms: 5_000,
        generation_ms: 10_000,
        output_tokens: 256,
    };
    let profile_ref = || {
        ProfileRef::new(
            "00000000-0000-4000-8000-000000000191",
            1,
            unleash_domain::Sha256Digest::from_bytes(b"profile"),
        )
        .unwrap()
    };
    let auth = serde_json::json!({"kind": "secret_ref", "secret_ref": "sec:vllm"});
    // vLLM sans placement explicite => SelfHostedPrivate par défaut.
    let public = remote_profile_payload(
        "vllm",
        "openai_chat_completions",
        "https://8.8.8.8/v1",
        "qwen2.5-coder-32b",
        &auth,
        None,
    );
    assert_eq!(
        public.effective_placement_class(),
        unleash_protocol::PlacementClass::SelfHostedPrivate
    );
    assert!(
        super::prepare_remote_request(&public, profile_ref(), &history, limits).is_err(),
        "OPUS-191 : un self_hosted_private vers une IP publique littérale ne doit pas être préparé"
    );
    let private = remote_profile_payload(
        "vllm",
        "openai_chat_completions",
        "https://10.0.0.5/v1",
        "qwen2.5-coder-32b",
        &auth,
        None,
    );
    let Ok(super::Request::Remote(request)) =
        super::prepare_remote_request(&private, profile_ref(), &history, limits)
    else {
        panic!("un self_hosted_private RFC 1918 doit rester préparable");
    };
    assert_eq!(
        request.placement(),
        unleash_protocol::PlacementClass::SelfHostedPrivate
    );
}
