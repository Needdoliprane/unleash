//! Actual common scheduler decisions for chat, without starting an HTTP exchange.
#![expect(clippy::unwrap_used, reason = "Contract fixtures and assertions")]
use unleash_store as fixture_store;
#[allow(dead_code)]
#[path = "../../unleash-store/tests/support/provider_probe_generation_fixture.rs"]
mod profile;
use unleash_domain::{CommandId, RequestId};
use unleash_protocol::ConversationAssistantRequest;
use unleash_store::conversations::{
    ConversationSubjectKind, MessageAudience, SendHumanMessageRequest,
};
use unleash_store::{StoreConfig, UnleashStore};
use uuid::Uuid;
fn setup() -> (UnleashStore, tempfile::TempDir) {
    let dir = unleash_testkit::local_test_dir("chat-common-admission").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    store
        .configure_execution_pool(unleash_store::ExecutionPoolParams::default())
        .unwrap();
    store
        .register_principal("user:profile", "user", "user:profile")
        .unwrap();
    let mut prepared = profile::prepare(&store, 1, None, "model");
    let mut value = serde_json::to_value(&prepared.configuration.payload).unwrap();
    value["limits"]["max_inflight"] = serde_json::json!(50);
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
        .finish_conversation_turn(active[0].turn_id, "certain_no_dispatch".into())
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
