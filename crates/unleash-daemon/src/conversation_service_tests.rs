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
