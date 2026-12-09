// SPDX-License-Identifier: Apache-2.0
//! Source authority is read from the role retained by a real dormant bootstrap, without a fake invocation.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "Contract fixtures and assertions"
)]
use unleash_store as fixture_store;
#[allow(dead_code)]
#[path = "support/provider_probe_generation_fixture.rs"]
mod profile;
use serde_json::{Value, json};
use unleash_domain::{AgentId, CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{
    CommandEnvelope, ConversationAssistantRequest, ProtocolVersion, ReceiptState, canonical_sha256,
};
use unleash_store::conversations::{
    ConversationSubjectKind, MessageAudience, SendHumanMessageRequest,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    SettingsPatch, SettingsScopeKind, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};
use uuid::Uuid;
const PROJECT: ProjectId = ProjectId::from_u128(0xcf01);
const AGENT: AgentId = AgentId::from_u128(0xcf02);
const ROLE: &str = "conversation-bootstrap-source@1";

fn envelope(
    store: &UnleashStore,
    id: u128,
    kind: &str,
    target: Uuid,
    payload: &Value,
    revision: u64,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: store.daemon_state().unwrap().authority_generation,
        actor_ref: None,
        project_id: Some(PROJECT),
        aggregate_id: target,
        expected_revision: Revision::new(revision),
        command_type: kind.into(),
        payload: payload.as_object().unwrap().clone(),
    }
}
fn policy(store: &UnleashStore, allowed: bool, forbidden: bool) {
    let digest = store
        .get_provider_profile_snapshot(profile::PROFILE, 1, Some(PROJECT))
        .unwrap()
        .value
        .unwrap()
        .configuration_digest;
    let profiles = if allowed {
        json!([{"profile_id":profile::PROFILE,"profile_version":1,"digest":digest}])
    } else {
        json!([])
    };
    let change = json!({"operation":"publish","policy_id":"chat.bootstrap",
        "allowed_profiles":profiles,"allowed_capabilities":["text"],"fallback_profiles":[],
        "limits":{"max_llm_calls":u64::from(!forbidden),"max_output_tokens":if forbidden {0}else{32},"max_cost_microusd":1_000_000,"max_duration_seconds":5}});
    store.commit_command(CommitCommandRequest{
        actor_id:profile::actor(),envelope:envelope(store,20,"SetSettings",PROJECT.as_uuid(),
            &json!({"scope_kind":"project","scope_id":PROJECT,"patch":{"model_policy_version":change}}),0),
        target_aggregate:AggregateKind::Settings,operation_id:None,receipt_state:ReceiptState::Completed,result_ref:None,
        retention_days_override:None,fence_assertion:None,
        mutation:CommandMutation::SetSettingsWithModelConfiguration{scope_kind:SettingsScopeKind::Project,
            scope_id:PROJECT.to_string(),caller:CallerAuthority{actor_id:profile::actor(),role:CallerRole::HumanOperator},
            patch:SettingsPatch{execution_pool:None,retention_policy:None,confirm_retention_shortening:false,analyzer_paths:None,extra_typed:None},
            binding:None,policy:Some(Box::new(serde_json::from_value(change).unwrap()))},
        events:vec![],capacity_reservations:vec![],budget_reservations:vec![]}).unwrap();
}
fn setup(publish_policy: bool) -> (UnleashStore, tempfile::TempDir) {
    setup_with_forbidden(publish_policy, false)
}
fn setup_with_forbidden(
    publish_policy: bool,
    forbidden: bool,
) -> (UnleashStore, tempfile::TempDir) {
    let dir = unleash_testkit::local_test_dir("chat-bootstrap-source").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    store
        .register_principal("user:profile", "user", "user:profile")
        .unwrap();
    store.execute_in_writer_tx(WriteCriticality::Normal,|tx,now|{
        tx.execute("INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms,updated_at_ms) VALUES(?1,'Bootstrap source',1,'active',1,?2,?2)",rusqlite::params![PROJECT.to_string(),now.as_i64()])?;
        Ok(())
    }).unwrap();
    let preparation = profile::prepare(&store, 1, Some(PROJECT), "bounded-chat");
    store
        .commit_command(profile::request(&store, preparation, 10))
        .unwrap();
    if publish_policy {
        policy(&store, true, forbidden);
    }
    let role = json!({"title":"Conversation source","instructions_markdown":json!({
        "schema_version":"unleash.role.v1","role_id":"conversation-source","version":1,
        "scope":{"kind":"project","owner_id":PROJECT},"level":"N+2",
        "entry_skill":{"id":"fixture.control","version":1},
        "skills":[{"id":"fixture.control","version":1}],"contracts":[{"id":"fixture.control","version":1}],
        "model_policy":{"policy_ref":{"id":"chat.bootstrap","version":1},
            "required_capabilities":["text"],"fallback_allowed":false}
    }).to_string(),"contract":{},"permissions":[],"dependencies":[],"metadata":{}});
    let hash = profile::publish(&store, &role);
    let auth = store.active_authority_generation().unwrap();
    store.execute_in_writer_tx(WriteCriticality::Normal,move|tx,now|{
        let discovery=Uuid::from_u128(30).to_string();
        let evaluation=Uuid::from_u128(31).to_string();
        tx.execute("INSERT INTO discovery_receipts(discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms) VALUES(?1,?2,'create',?3,?4)",rusqlite::params![discovery,auth.to_string(),hash.to_string(),now.as_i64()])?;
        tx.execute("INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision) VALUES('role','project',?1,'conversation-source','active',1)",[PROJECT.to_string()])?;
        tx.execute("INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms) VALUES(?1,'role','conversation-source','[]','test','passed',?2,?3)",rusqlite::params![evaluation,hash.to_string(),now.as_i64()])?;
        tx.execute("INSERT INTO registry_versions(registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,schema_version,content_hash,publication_state,author_principal_id,discovery_receipt_id,evaluation_report_id,published_at_ms) VALUES(?1,'role','project',?2,'conversation-source',1,1,?3,'published','user:profile',?4,?5,?6)",rusqlite::params![ROLE,PROJECT.to_string(),hash.to_string(),discovery,evaluation,now.as_i64()])?;
        tx.execute("INSERT INTO object_references(reference_id,object_hash,owner_kind,owner_id,source_field,state) VALUES(?1,?2,'registry_version',?3,'content_hash','live')",rusqlite::params![Uuid::from_u128(32).to_string(),hash.to_string(),ROLE])?;
        Ok(())
    }).unwrap();
    let digest = unleash_domain::Sha256Digest::from_bytes(ROLE.as_bytes());
    let bytes = digest.as_raw_bytes().first_chunk::<16>().copied().unwrap();
    store.bootstrap_project_leader(envelope(&store,40,"CreateAgent",AGENT.as_uuid(),
        &json!({"mode":"bootstrap_project_leader","level":"N+2","role_binding_ref":Uuid::from_bytes(bytes),"objective":"Bounded conversation source"}),0),
        CallerAuthority{actor_id:profile::actor(),role:CallerRole::HumanOperator},|_|Ok(())).unwrap();
    (store, dir)
}
fn message_request(store: &UnleashStore, id: u128) -> SendHumanMessageRequest {
    SendHumanMessageRequest {
        actor_id: profile::actor(),
        command_id: CommandId::from_u128(id),
        request_id: RequestId::from_u128(id),
        authority_generation: store.active_authority_generation().unwrap(),
        conversation_id: Some(Uuid::from_u128(id)),
        project_id: Some(PROJECT),
        mission_id: None,
        subject_kind: ConversationSubjectKind::Agent,
        subject_id: AGENT.to_string(),
        title: None,
        sender_principal_id: "user:profile".into(),
        recipient_agent_id: None,
        audience: MessageAudience::Project,
        body_text: "Explain this source".into(),
        attachments: vec![],
        visible_to_n2: true,
        needs_processing: false,
        scheduled_invocation_id: None,
    }
}
fn ask(
    store: &UnleashStore,
    id: u128,
) -> Result<unleash_store::conversations::SendHumanMessageResult, StoreError> {
    ask_with_processing(store, id, false)
}
fn ask_with_processing(
    store: &UnleashStore,
    id: u128,
    needs_processing: bool,
) -> Result<unleash_store::conversations::SendHumanMessageResult, StoreError> {
    let mut request = message_request(store, id);
    request.needs_processing = needs_processing;
    request.audience = MessageAudience::N2Visible;
    let assistant: ConversationAssistantRequest =
        serde_json::from_value(json!({"profile_id":profile::PROFILE,"profile_version":1,
        "model_policy":"allowed_bounded","max_output_tokens":128,"timeout_ms":60000}))
        .unwrap();
    store.send_human_message_with_assistant(
        request,
        assistant,
        unleash_store::decisions::active_progress_policy(),
    )
}
#[test]
fn t_chat_dormant_bootstrap_role_authorizes_explicit_profile_without_source_invocation() {
    let (store, _dir) = setup(true);
    let before: i64 = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT count(*) FROM invocations WHERE agent_id=?1",
                [AGENT.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(before, 0);
    let result = ask(&store, 50).unwrap();
    let turn: String = store
        .read_snapshot(move |db, _| {
            Ok(db.query_row(
                "SELECT turn_id FROM conversation_turns WHERE message_id=?1",
                [result.message.message_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let (context, _) = store
        .conversation_turn_context(turn.parse().unwrap())
        .unwrap();
    assert_eq!(
        context.max_output_tokens, 32,
        "pinned source token ceiling applies"
    );
    assert!(context.deadline_ms.as_i64() - store.config().clock.now_ms().as_i64() <= 5000);
    assert_eq!(context.profile.profile_id, profile::PROFILE);
    assert_eq!(
        context.profile_digest,
        canonical_sha256(&context.profile).unwrap()
    );
    let after: i64 = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT count(*) FROM invocations WHERE agent_id=?1",
                [AGENT.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        after, 0,
        "resolving source authority never fabricates an invocation"
    );
    store.shutdown().unwrap();
}
#[test]
fn t_chat_dormant_bootstrap_missing_pinned_policy_refuses_without_activation() {
    let (store, _dir) = setup(false);
    assert!(ask(&store, 51).is_err());
    let turns: i64 = store
        .read_snapshot(|db, _| {
            Ok(db.query_row("SELECT count(*) FROM conversation_turns", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(turns, 0);
    store.shutdown().unwrap();
}

#[test]
fn t_chat_dormant_bootstrap_source_zero_calls_overrides_client_allowed() {
    let (store, _dir) = setup_with_forbidden(true, true);
    let error = ask(&store, 52).unwrap_err();
    assert_eq!(
        error.reason_code(),
        Some(unleash_protocol::ReasonCode::ModelCallsForbidden)
    );
    let (turns,dispatches):(i64,i64)=store.read_snapshot(|db,_| Ok(db.query_row(
        "SELECT (SELECT count(*) FROM conversation_turns),(SELECT count(*) FROM broker_dispatches)",[],|r|Ok((r.get(0)?,r.get(1)?)))?)).unwrap();
    assert_eq!(
        (turns, dispatches),
        (0, 0),
        "client allowed cannot activate a forbidden source"
    );
    store.shutdown().unwrap();
}

#[test]
fn t_chat_explicit_assistant_is_the_only_execution_even_for_notification_audience() {
    let (store, _dir) = setup(true);
    let result = ask_with_processing(&store, 53, true).unwrap();
    assert!(
        !result.message.needs_processing,
        "model turn must not also wake the historical worker"
    );
    let (turns,invocations,chains):(i64,i64,i64)=store.read_snapshot(|db,_|Ok(db.query_row(
        "SELECT (SELECT count(*) FROM conversation_turns),(SELECT count(*) FROM invocations),(SELECT count(*) FROM decision_chains)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?)).unwrap();
    assert_eq!(
        (turns, invocations, chains),
        (1, 1, 0),
        "one explicit text request has one durable conversational invocation"
    );
    store.shutdown().unwrap();
}
