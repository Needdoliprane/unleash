// SPDX-License-Identifier: Apache-2.0
//! Real `SQLite` chat transactions, pinned profiles and durable cancellation.
#![expect(
    clippy::unwrap_used,
    reason = "Synthetic fixtures and contract assertions"
)]
use serde_json::json;
use unleash_store as fixture_store;
#[allow(dead_code)]
#[path = "support/provider_probe_generation_fixture.rs"]
mod profile;
use unleash_domain::{CommandId, ModelPolicy, ProjectId, RequestId};
use unleash_protocol::{ConversationAssistantRequest, ConversationTurnState, ReasonCode};
use unleash_store::conversations::{
    ConversationSubjectKind, GetConversationQuery, InterruptionTarget, MessageAudience,
    RequestInterruptionRequest, SendHumanMessageRequest,
};
use unleash_store::{StoreConfig, StoreError, UnleashStore, WriteCriticality};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
const PROJECT: ProjectId = ProjectId::from_u128(0xc110);
const CONV: Uuid = Uuid::from_u128(0xc111);
fn fixture() -> (UnleashStore, tempfile::TempDir) {
    fixture_with_observer(std::sync::Arc::new(unleash_store::NoopCutpointObserver))
}
fn fixture_with_observer(
    observer: std::sync::Arc<dyn unleash_store::CutpointObserver>,
) -> (UnleashStore, tempfile::TempDir) {
    let dir = local_test_dir("chat-turn").unwrap();
    let mut config = StoreConfig::new(dir.path());
    config.cutpoints = observer;
    let store = UnleashStore::open(config).unwrap();
    store
        .register_principal("user:profile", "user", "user:profile")
        .unwrap();
    store.execute_in_writer_tx(WriteCriticality::Normal,|tx,now|{
   tx.execute("INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms,updated_at_ms) VALUES(?1,'New chat project',1,'active',1,?2,?2)",rusqlite::params![PROJECT.to_string(),now.as_i64()])?;
   Ok(())
 }).unwrap();
    let prepared = profile::prepare(&store, 1, Some(PROJECT), "fixture-model");
    store
        .commit_command(profile::request(&store, prepared, 100))
        .unwrap();
    (store, dir)
}
fn request(store: &UnleashStore, id: u128) -> SendHumanMessageRequest {
    SendHumanMessageRequest {
        actor_id: profile::actor(),
        command_id: CommandId::from_u128(id),
        request_id: RequestId::from_u128(id),
        authority_generation: store.daemon_state().unwrap().authority_generation,
        conversation_id: Some(CONV),
        project_id: Some(PROJECT),
        mission_id: None,
        subject_kind: ConversationSubjectKind::Project,
        subject_id: PROJECT.to_string(),
        title: None,
        sender_principal_id: "user:profile".into(),
        recipient_agent_id: None,
        audience: MessageAudience::Project,
        body_text: "Explain the local ledger".into(),
        attachments: vec![],
        visible_to_n2: true,
        needs_processing: false,
        scheduled_invocation_id: None,
    }
}
fn assistant() -> ConversationAssistantRequest {
    serde_json::from_value(json!({"profile_id":profile::PROFILE,"profile_version":1,"model_policy":"allowed_bounded","max_output_tokens":64,"timeout_ms":60_000})).unwrap()
}
fn send(
    store: &UnleashStore,
    id: u128,
) -> Result<unleash_store::conversations::SendHumanMessageResult, StoreError> {
    store.send_human_message_with_assistant(
        request(store, id),
        assistant(),
        unleash_store::decisions::active_progress_policy(),
    )
}
#[test]
fn t_chat_atomic_message_invocation_context_and_replay() {
    let (store, _dir) = fixture();
    let first = send(&store, 101).unwrap();
    let replay = send(&store, 101).unwrap();
    assert!(replay.replayed);
    assert_eq!(first.message.message_id, replay.message.message_id);
    let detail = store
        .get_conversation(GetConversationQuery {
            conversation_id: CONV,
            limit: None,
            offset: None,
        })
        .unwrap()
        .value;
    assert_eq!(detail.messages.len(), 1);
    assert_eq!(detail.assistant_turns.len(), 1);
    assert_eq!(
        detail
            .assistant_turns
            .first()
            .expect("one queued turn")
            .state,
        ConversationTurnState::Queued
    );
    assert_eq!(detail.conversation.title, "Explain the local ledger");
    assert_eq!(
        detail.conversation.last_message_preview,
        "Explain the local ledger"
    );
    store.read_snapshot(|db,_|{
  let (turns,invocations,agents):(i64,i64,i64)=db.query_row("SELECT (SELECT count(*) FROM conversation_turns),(SELECT count(*) FROM invocations),(SELECT count(*) FROM agents WHERE level='N+2')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
  assert_eq!((turns,invocations,agents),(1,1,1));
  assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
  Ok(())
 }).unwrap();
    store.shutdown().unwrap();
}
#[test]
fn t_chat_forbidden_creates_no_message_agent_or_invocation() {
    let (store, _dir) = fixture();
    let mut forbidden = assistant();
    forbidden.model_policy = ModelPolicy::Forbidden;
    let result = store.send_human_message_with_assistant(
        request(&store, 102),
        forbidden,
        unleash_store::decisions::active_progress_policy(),
    );
    assert!(matches!(
        result,
        Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            ..
        })
    ));
    store.read_snapshot(|db,_|{
  let count:i64=db.query_row("SELECT (SELECT count(*) FROM conversation_messages)+(SELECT count(*) FROM conversation_turns)+(SELECT count(*) FROM agents)",[],|r|r.get(0))?;
  assert_eq!(count,0);Ok(())
 }).unwrap();
    store.shutdown().unwrap();
}
#[test]
fn t_chat_interruption_is_durable_and_queued_work_cannot_dispatch() {
    let (store, _dir) = fixture();
    send(&store, 103).unwrap();
    let turn = store
        .queued_conversation_turns()
        .unwrap()
        .into_iter()
        .next()
        .expect("one queued turn");
    let (context, _) = store.conversation_turn_context(turn).unwrap();
    store
        .request_interruption(RequestInterruptionRequest {
            actor_id: profile::actor(),
            command_id: CommandId::from_u128(104),
            request_id: RequestId::from_u128(104),
            authority_generation: context.authority_generation,
            expected_revision: unleash_domain::Revision::new(1),
            target: InterruptionTarget::Invocation(context.invocation_id),
            reason: "Stop this answer".into(),
        })
        .unwrap();
    assert!(store.conversation_turn_cancelled(turn).unwrap());
    store.shutdown().unwrap();
}

struct PrepareBarrier {
    armed: std::sync::atomic::AtomicBool,
    arrivals: std::sync::atomic::AtomicUsize,
    barrier: std::sync::Barrier,
}
impl unleash_store::CutpointObserver for PrepareBarrier {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), StoreError> {
        if point == unleash_store::StoreCutpoint::C10aAfterPrepPin
            && self.armed.load(std::sync::atomic::Ordering::SeqCst)
            && self
                .arrivals
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                < 2
        {
            self.barrier.wait();
        }
        Ok(())
    }
}
#[test]
fn t_chat_concurrent_same_command_retires_losing_preparation_references() {
    let observer = std::sync::Arc::new(PrepareBarrier {
        armed: std::sync::atomic::AtomicBool::new(false),
        arrivals: std::sync::atomic::AtomicUsize::new(0),
        barrier: std::sync::Barrier::new(2),
    });
    let (store, _dir) = fixture_with_observer(observer.clone());
    let store = std::sync::Arc::new(store);
    observer
        .armed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let first = std::sync::Arc::clone(&store);
    let left = std::thread::spawn(move || send(&first, 105).unwrap());
    let second = std::sync::Arc::clone(&store);
    let right = std::thread::spawn(move || send(&second, 105).unwrap());
    let left = left.join().unwrap();
    let right = right.join().unwrap();
    assert_eq!(left.receipt.receipt_id, right.receipt.receipt_id);
    assert_ne!(left.replayed, right.replayed);
    store.read_snapshot(|db,_|{
 let orphans:i64=db.query_row("SELECT count(*) FROM object_references r WHERE r.owner_kind='conversation_turn' AND r.state='live' AND NOT EXISTS(SELECT 1 FROM conversation_turns t WHERE t.turn_id=r.owner_id)",[],|r|r.get(0))?;
 assert_eq!(orphans,0,"losing preparation must have no live durable references");
 let turns:i64=db.query_row("SELECT count(*) FROM conversation_turns",[],|r|r.get(0))?;
 assert_eq!(turns,1);Ok(())
 }).unwrap();
    std::sync::Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .unwrap();
}
#[test]
fn t_chat_nonhuman_principal_cannot_activate_a_root_interlocutor() {
    let (store, _dir) = fixture();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
            tx.execute(
                "UPDATE principals SET principal_kind='service' WHERE principal_id='user:profile'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        send(&store, 106),
        Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            ..
        })
    ));
    assert!(store.queued_conversation_turns().unwrap().is_empty());
    store.shutdown().unwrap();
}

#[test]
fn t_m58_chat_auto_title_truncates_on_word_boundary_with_ellipsis() {
    let (store, _dir) = fixture();
    let mut req = request(&store, 107);
    req.body_text =
        "[OVPT-UNLEASH-LIVE-CHAT-20261214-ABCD12] Présente en 3 points concis comment maîtriser le coût et la souveraineté d'un workflow IA multi-fournisseurs."
            .into();
    store
        .send_human_message_with_assistant(
            req,
            assistant(),
            unleash_store::decisions::active_progress_policy(),
        )
        .unwrap();
    let detail = store
        .get_conversation(GetConversationQuery {
            conversation_id: CONV,
            limit: None,
            offset: None,
        })
        .unwrap()
        .value;
    assert!(
        detail.conversation.title.chars().count() <= 80,
        "auto-title must stay <= 80 chars: {:?}",
        detail.conversation.title
    );
    assert!(
        detail.conversation.title.ends_with('…'),
        "truncated auto-title must end with ellipsis: {:?}",
        detail.conversation.title
    );
    assert!(
        !detail.conversation.title.contains("maît…")
            && !detail.conversation.title.ends_with("maît"),
        "auto-title must break cleanly on a word boundary: {:?}",
        detail.conversation.title
    );
    store.shutdown().unwrap();
}
