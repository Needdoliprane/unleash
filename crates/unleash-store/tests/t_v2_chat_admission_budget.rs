//! Chat invocations share the global pool and reserve their bounded cost atomically.
//! Synthetic SQLite evidence only: no provider, socket, credential or billable dispatch.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Synthetic fixtures and explicit durable contract assertions"
)]

use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use unleash_store as fixture_store;
#[allow(dead_code, reason = "Existing shared synthetic admission fixture")]
#[path = "common/admission_fixture.rs"]
mod pool;
#[allow(dead_code, reason = "Existing shared immutable profile fixture")]
#[path = "support/provider_probe_generation_fixture.rs"]
mod profile;

use unleash_domain::{
    AccountId, AgentId, CommandId, InvocationId, MicrosAmount, ProjectId, RequestId, Revision,
    Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, ConversationAssistantRequest, ProtocolVersion, ReceiptState, canonical_sha256,
    canonicalize_to_vec,
};
use unleash_store::conversation_turns::AdmittedConversationTurn;
use unleash_store::conversations::{
    ConversationSubjectKind, MessageAudience, SendHumanMessageRequest,
};
use unleash_store::{
    AdmissionDecision, AdmissionOutcome, AdmissionUnit, AggregateKind, BudgetScopeType,
    CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest, ExecutionPoolParams,
    SettingsPatch, SettingsScopeKind, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

const PROJECT: ProjectId = ProjectId::from_uuid(pool::PROJECT);
const GLOBAL: AccountId = AccountId::from_u128(0xca01);
const PROJECT_ACCOUNT: AccountId = AccountId::from_u128(0xca02);
const PROVIDER: AccountId = AccountId::from_u128(0xca03);
const SOURCE: AgentId = AgentId::from_u128(1001);

fn fixture(
    mixed: bool,
    remote: bool,
) -> (
    UnleashStore,
    tempfile::TempDir,
    Arc<ManualClock>,
    Option<Sha256Digest>,
) {
    let dir = local_test_dir("v2-chat-admission-budget").unwrap();
    let clock = Arc::new(ManualClock::new(10_000));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    let store = UnleashStore::open(config).unwrap();
    let evidence = if mixed {
        Some(pool::seed(&store, false))
    } else {
        store
            .configure_execution_pool(ExecutionPoolParams::default())
            .unwrap();
        store.execute_in_writer_tx(WriteCriticality::Normal,|tx,now|{
   tx.execute("INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms,updated_at_ms) VALUES(?1,'Chat budget fixture',1,'active',1,?2,?2)",rusqlite::params![PROJECT.to_string(),now.as_i64()])?;Ok(())
  }).unwrap();
        None
    };
    store
        .register_principal("user:profile", "user", "user:profile")
        .unwrap();
    let mut prepared = profile::prepare(&store, 1, Some(PROJECT), "bounded-chat");
    let mut payload = serde_json::to_value(&prepared.configuration.payload).unwrap();
    payload["limits"]["max_inflight"] = json!(50);
    if remote {
        payload["provider_kind"] = json!("openai_compatible");
        payload["endpoint"] = json!("https://fixture.invalid/v1");
        payload["locality"] = json!("approved_remote");
        payload["pricing"] = json!({"kind":"user_declared","entry":{
   "currency":"USD","input_micros_per_million":1_000_000,
   "cached_input_micros_per_million":3_000_000,"cache_write_micros_per_million":2_000_000,
   "output_micros_per_million":2_000_000,"observed_at_ms":0,"valid_until_ms":120_000,"source_url":null
  },"stale_policy":"block"});
    }
    prepared.configuration.payload = serde_json::from_value(payload).unwrap();
    prepared.content_object_hash = profile::publish(&store, &prepared.configuration);
    store
        .commit_command(profile::request(&store, prepared, 0xca10))
        .unwrap();
    (store, dir, clock, evidence)
}
fn request(store: &UnleashStore, id: u128, source: bool) -> SendHumanMessageRequest {
    SendHumanMessageRequest {
        actor_id: profile::actor(),
        command_id: CommandId::from_u128(id),
        request_id: RequestId::from_u128(id),
        authority_generation: store.daemon_state().unwrap().authority_generation,
        conversation_id: Some(Uuid::from_u128(0xca00_0000 + id)),
        project_id: Some(PROJECT),
        mission_id: None,
        subject_kind: if source {
            ConversationSubjectKind::Agent
        } else {
            ConversationSubjectKind::Project
        },
        subject_id: if source {
            SOURCE.to_string()
        } else {
            PROJECT.to_string()
        },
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
fn assistant(tokens: u64, timeout: u64) -> ConversationAssistantRequest {
    serde_json::from_value(json!({"profile_id":profile::PROFILE,"profile_version":1,
 "model_policy":"allowed_bounded","max_output_tokens":tokens,"timeout_ms":timeout}))
    .unwrap()
}
fn queue(store: &UnleashStore, id: u128, source: bool, tokens: u64, timeout: u64) -> Uuid {
    let result = store
        .send_human_message_with_assistant(
            request(store, id, source),
            assistant(tokens, timeout),
            unleash_store::decisions::active_progress_policy(),
        )
        .unwrap();
    let turn: String = store
        .read_snapshot(move |db, _| {
            Ok(db.query_row(
                "SELECT turn_id FROM conversation_turns WHERE message_id=?1",
                [result.message.message_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let turn = turn.parse().unwrap();
    let (context, _) = store.conversation_turn_context(turn).unwrap();
    // This is the Chat discriminant, not a generic invocation relabelled by this test.
    store.read_snapshot(move|db,_|{
  let(state,invocation):(String,String)=db.query_row(
   "SELECT i.state,t.invocation_id FROM conversation_turns t JOIN invocations i USING(invocation_id) WHERE t.turn_id=?1",
   [turn.to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?;
  assert_eq!(state,"queued");assert_eq!(invocation,context.invocation_id.to_string());Ok(())
 }).unwrap();
    // Read the real retained bundle rather than infer a kind from the agent's level.
    let hash: String = store
        .read_snapshot(move |db, _| {
            Ok(db.query_row(
                "SELECT effective_bundle_hash FROM invocations WHERE invocation_id=?1",
                [context.invocation_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let bytes = store
        .read_verified_object_bytes(hash.parse().unwrap())
        .unwrap();
    let bundle: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(bundle["kind"], "conversation_assistant");
    if context.profile.payload.locality() == unleash_domain::DataLocality::LocalOnly {
        // Explicit synthetic servers isolate the global pool from the separate
        // per-server guard. This is not an OS identity observation or attestation.
        let server =
            canonical_sha256(&format!("synthetic-independent-chat-server:{turn}")).unwrap();
        store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            assert_eq!(tx.execute("UPDATE conversation_turns SET local_server_key=?2 WHERE turn_id=?1 AND state='queued'",
                rusqlite::params![turn.to_string(),server.to_string()])?, 1);
            Ok(())
        }).unwrap();
    }
    turn
}
fn admit(store: &UnleashStore, turn: Uuid) -> Result<Option<AdmittedConversationTurn>, StoreError> {
    let (context, _) = store.conversation_turn_context(turn)?;
    store
        .admit_conversation_turn(turn, move |snapshot, unit, budgets| {
            assert_eq!(unit, AdmissionUnit::Invocation(context.invocation_id));
            assert!(
                snapshot
                    .queued
                    .iter()
                    .any(|candidate| candidate.unit == unit)
            );
            Ok((
                AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: BTreeMap::from([(Some(PROJECT), 0)]),
                    consecutive_controls: 0,
                    budgets,
                },
                (),
            ))
        })
        .map(|(admitted, ())| admitted)
}
fn no_dispatch_or_assistant(store: &UnleashStore, turn: Uuid) {
    let (context, _) = store.conversation_turn_context(turn).unwrap();
    store
        .read_snapshot(move |db, _| {
            let (dispatches, responses): (i64, i64) = db.query_row(
                "SELECT (SELECT COUNT(*) FROM broker_dispatches WHERE action_id=?1),
    (SELECT COUNT(*) FROM conversation_turns WHERE turn_id=?2 AND response_message_id IS NOT NULL)",
                rusqlite::params![context.action_id.to_string(), turn.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!((dispatches, responses), (0, 0));
            Ok(())
        })
        .unwrap();
}
fn no_chat_reservation(store: &UnleashStore, turn: Uuid) {
    let (context, _) = store.conversation_turn_context(turn).unwrap();
    store.read_snapshot(move|db,_|{
  let(count,attempts,actions,calls):(i64,i64,i64,i64)=db.query_row(
   "SELECT (SELECT COUNT(*) FROM capacity_reservations WHERE owner_type='agent_invocation' AND owner_id=?1),
   (SELECT COUNT(*) FROM invocation_attempts WHERE invocation_id=?1),
   (SELECT COUNT(*) FROM actions WHERE invocation_id=?1),
   (SELECT COUNT(*) FROM model_calls WHERE invocation_id=?1)",
   [context.invocation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
  assert_eq!((count,attempts,actions,calls),(0,0,0,0));Ok(())
 }).unwrap();
    no_dispatch_or_assistant(store, turn);
}
fn peer_admit(store: &UnleashStore, evidence: Sha256Digest, n: u128) {
    pool::observe(store, evidence);
    let snapshot = store.execution_admission_snapshot(pool::POOL).unwrap();
    let unit = pool::unit(n);
    let outcome = store
        .commit_execution_admission(pool::POOL, snapshot.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit,
                deficit_deltas: BTreeMap::from([(Some(PROJECT), 0)]),
                consecutive_controls: 0,
                budgets: vec![],
            })
        })
        .unwrap();
    assert!(matches!(outcome,AdmissionOutcome::Admitted(commit) if commit.unit==unit));
}
fn account(store: &UnleashStore, id: AccountId, kind: BudgetScopeType, scope: &str, limit: u64) {
    store
        .upsert_budget_account(id, kind, scope, "USD", MicrosAmount::new(limit))
        .unwrap();
}
fn budgets(store: &UnleashStore, provider_limit: u64) {
    account(store, GLOBAL, BudgetScopeType::Global, "global", 1_000_000);
    account(
        store,
        PROJECT_ACCOUNT,
        BudgetScopeType::Project,
        &PROJECT.to_string(),
        1_000_000,
    );
    account(
        store,
        PROVIDER,
        BudgetScopeType::Provider,
        "openai_compatible",
        provider_limit,
    );
}

#[test]
fn t_v2_chat_mixed_pool_five_fifty_and_released_slot_share_one_reservation() {
    let (store, _dir, _clock, evidence) = fixture(true, false);
    let evidence = evidence.unwrap();
    let first = queue(&store, 0xcb01, false, 64, 60_000);
    for number in [1, 2, 3, 4, 5] {
        peer_admit(&store, evidence, number);
    }
    let full = store.execution_pool_state(pool::POOL).unwrap();
    assert_eq!(
        (
            full.requested_limit,
            full.current_occupation,
            full.hard_limit
        ),
        (5, 5, 50)
    );
    assert!(matches!(
        admit(&store, first),
        Err(StoreError::CapacityBlocked(_))
    ));
    no_chat_reservation(&store, first);
    store
        .configure_execution_pool(ExecutionPoolParams {
            requested_limit: 50,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let daemon = store.daemon_state().unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            for n in 10..54 {
                pool::seed_invocation(tx, n, pool::PROJECT, false, evidence, &daemon, now)?;
            }
            Ok(())
        })
        .unwrap();
    for n in 10..54 {
        peer_admit(&store, evidence, n);
    }
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        49
    );
    let admitted = admit(&store, first).unwrap().unwrap();
    assert_eq!(
        admitted.admission.unit,
        AdmissionUnit::Invocation(admitted.context.invocation_id)
    );
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        50
    );
    let extra = queue(&store, 0xcb02, false, 64, 60_000);
    assert!(matches!(
        admit(&store, extra),
        Err(StoreError::CapacityBlocked(_))
    ));
    no_chat_reservation(&store, extra);
    assert!(
        store
            .configure_execution_pool(ExecutionPoolParams {
                requested_limit: 51,
                ..ExecutionPoolParams::default()
            })
            .is_err()
    );
    store
        .finish_conversation_turn(first, "certain_no_dispatch".into())
        .unwrap();
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        49
    );
    let resumed = admit(&store, extra).unwrap().unwrap();
    assert!(
        admit(&store, extra).is_err(),
        "an admitted chat turn cannot reserve twice"
    );
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        50
    );
    store.read_snapshot(move|db,_|{
  let(held,attempts):(i64,i64)=db.query_row(
   "SELECT (SELECT COUNT(*) FROM capacity_reservations WHERE owner_type='agent_invocation' AND owner_id=?1 AND state='held'),
    (SELECT COUNT(*) FROM invocation_attempts WHERE invocation_id=?1)",
   [resumed.context.invocation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?;
  assert_eq!((held,attempts),(1,1));Ok(())
 }).unwrap();
    no_dispatch_or_assistant(&store, first);
    no_dispatch_or_assistant(&store, extra);
    store.shutdown().unwrap();
}
#[test]
fn t_v2_chat_remote_budget_refusal_is_atomic_then_release_recovers_exact_accounts() {
    let (store, _dir, _clock, _) = fixture(false, true);
    budgets(&store, 1);
    let turn = queue(&store, 0xcb11, false, 64, 60_000);
    assert!(matches!(
        admit(&store, turn),
        Err(StoreError::BudgetExhausted { .. })
    ));
    no_chat_reservation(&store, turn);
    for id in [GLOBAL, PROJECT_ACCOUNT, PROVIDER] {
        assert_eq!(
            store.budget_account(id).unwrap().reserved_micros,
            MicrosAmount::ZERO
        );
    }
    account(
        &store,
        PROVIDER,
        BudgetScopeType::Provider,
        "openai_compatible",
        1_000_000,
    );
    let admitted = admit(&store, turn).unwrap().unwrap();
    // Published tariff: input/cache worst-case 3 micros/UTF-8 byte; output 2 micros/token.
    let expected = u64::try_from(
        canonicalize_to_vec(&admitted.context.messages)
            .unwrap()
            .len(),
    )
    .unwrap()
        * 3
        + 64 * 2;
    for id in [GLOBAL, PROJECT_ACCOUNT, PROVIDER] {
        assert_eq!(
            store.budget_account(id).unwrap().reserved_micros,
            MicrosAmount::new(expected)
        );
    }
    assert!(admit(&store, turn).is_err());
    for id in [GLOBAL, PROJECT_ACCOUNT, PROVIDER] {
        assert_eq!(
            store.budget_account(id).unwrap().reserved_micros,
            MicrosAmount::new(expected)
        );
    }
    store
        .finish_conversation_turn(turn, "certain_no_dispatch".into())
        .unwrap();
    for id in [GLOBAL, PROJECT_ACCOUNT, PROVIDER] {
        let b = store.budget_account(id).unwrap();
        assert_eq!(
            (b.reserved_micros, b.spent_micros),
            (MicrosAmount::ZERO, MicrosAmount::ZERO)
        );
    }
    let next = queue(&store, 0xcb12, false, 64, 60_000);
    assert!(admit(&store, next).unwrap().is_some());
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        1
    );
    no_dispatch_or_assistant(&store, turn);
    no_dispatch_or_assistant(&store, next);
    store.shutdown().unwrap();
}
#[test]
fn t_v2_chat_remote_requires_accounts_and_local_does_not_invent_billable_cost() {
    let (store, _dir, _clock, _) = fixture(false, true);
    let turn = queue(&store, 0xcb21, false, 1, 1000);
    assert!(matches!(
        admit(&store, turn),
        Err(StoreError::BudgetExhausted { .. })
    ));
    no_chat_reservation(&store, turn);
    account(&store, GLOBAL, BudgetScopeType::Global, "global", 1_000_000);
    assert!(matches!(
        admit(&store, turn),
        Err(StoreError::BudgetExhausted { .. })
    ));
    no_chat_reservation(&store, turn);
    account(
        &store,
        PROJECT_ACCOUNT,
        BudgetScopeType::Project,
        &PROJECT.to_string(),
        1_000_000,
    );
    assert!(admit(&store, turn).unwrap().is_some());
    store.shutdown().unwrap();
    let (store, _dir, _clock, _) = fixture(false, false);
    account(&store, GLOBAL, BudgetScopeType::Global, "global", 0);
    let turn = queue(&store, 0xcb22, false, 1, 1000);
    assert!(admit(&store, turn).unwrap().is_some());
    assert_eq!(
        store.budget_account(GLOBAL).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
    no_dispatch_or_assistant(&store, turn);
    store.shutdown().unwrap();
}
#[test]
fn t_v2_chat_token_time_boundaries_and_queue_deadline_refuse_without_dispatch() {
    let (store, _dir, clock, _) = fixture(false, false);
    for (id, tokens, time) in [
        (0xcb30, 0, 1000),
        (0xcb31, 4097, 1000),
        (0xcb32, 1, 0),
        (0xcb33, 1, 60_001),
    ] {
        assert!(matches!(
            store.send_human_message_with_assistant(
                request(&store, id, false),
                assistant(tokens, time),
                unleash_store::decisions::active_progress_policy()
            ),
            Err(StoreError::InvalidArgument { .. })
        ));
    }
    let count: i64 = store
        .read_snapshot(|db, _| {
            Ok(db.query_row("SELECT COUNT(*) FROM conversation_turns", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(count, 0);
    let turn = queue(&store, 0xcb34, false, 4096, 60_000);
    let (context, _) = store.conversation_turn_context(turn).unwrap();
    assert_eq!(context.max_output_tokens, 4096);
    assert_eq!(context.deadline_ms.as_i64(), 70_000);
    clock.advance_ms(60_000);
    assert!(matches!(
        admit(&store, turn),
        Err(StoreError::InvalidArgument { .. })
    ));
    no_chat_reservation(&store, turn);
    store.shutdown().unwrap();
}

fn source_policy(store: &UnleashStore, id: u128, revision: u64, change: Value) {
    let authority = store.active_authority_generation().unwrap();
    store.commit_command(CommitCommandRequest{
  actor_id:profile::actor(),envelope:CommandEnvelope{protocol_version:ProtocolVersion,request_id:RequestId::from_u128(id),
   command_id:CommandId::from_u128(id),authority_generation:authority,actor_ref:None,project_id:Some(PROJECT),
   aggregate_id:PROJECT.as_uuid(),expected_revision:Revision::new(revision),command_type:"SetSettings".into(),
   payload:json!({"scope_kind":"project","scope_id":PROJECT,"patch":{"model_policy_version":change}}).as_object().unwrap().clone()},
  target_aggregate:AggregateKind::Settings,operation_id:None,receipt_state:ReceiptState::Completed,result_ref:None,
  retention_days_override:None,fence_assertion:None,
  mutation:CommandMutation::SetSettingsWithModelConfiguration{scope_kind:SettingsScopeKind::Project,scope_id:PROJECT.to_string(),
   caller:CallerAuthority{actor_id:profile::actor(),role:CallerRole::HumanOperator},
   patch:SettingsPatch{execution_pool:None,retention_policy:None,confirm_retention_shortening:false,analyzer_paths:None,extra_typed:None},
   binding:None,policy:Some(Box::new(serde_json::from_value(change).unwrap()))},
  events:vec![],capacity_reservations:vec![],budget_reservations:vec![]
 }).unwrap();
}
fn publish_source(store: &UnleashStore, limits: Value) {
    let digest = store
        .get_provider_profile_snapshot(profile::PROFILE, 1, Some(PROJECT))
        .unwrap()
        .value
        .unwrap()
        .configuration_digest;
    source_policy(
        store,
        0xcb40,
        0,
        json!({"operation":"publish","policy_id":"chat.source",
  "allowed_profiles":[{"profile_id":profile::PROFILE,"profile_version":1,"digest":digest}],
  "allowed_capabilities":["text"],"fallback_profiles":[],"limits":limits}),
    );
    let settings = store
        .read_settings_snapshot(SettingsScopeKind::Project, &PROJECT.to_string())
        .unwrap()
        .value;
    let mut policy = serde_json::to_value(&settings.model_policy_versions[0]).unwrap();
    policy["scope_kind"] = json!("project");
    policy["scope_id"] = json!(PROJECT);
    let bundle = json!({"schema_version":1,"role_model_policy":policy,"limits":limits});
    let hash = profile::publish(store, &bundle);
    assert_eq!(hash, canonical_sha256(&bundle).unwrap());
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,_|{
  // Existing generic source invocation fixture; its immutable document carries real published authority.
  tx.execute("INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
    SELECT ?1,schema_version,role_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,?1 FROM effective_bundles WHERE bundle_hash=?2",
    rusqlite::params![hash.to_string(),Uuid::from_u128(1).to_string()])?;
  tx.execute("UPDATE invocations SET effective_bundle_hash=?1 WHERE invocation_id=?2",rusqlite::params![hash.to_string(),InvocationId::from_u128(1).to_string()])?;
  Ok(())
 }).unwrap();
}
#[test]
fn t_v2_chat_source_token_time_cost_caps_and_revocation_are_retained() {
    let (store, _dir, clock, _) = fixture(true, true);
    budgets(&store, 1_000_000);
    publish_source(
        &store,
        json!({"max_llm_calls":1,"max_output_tokens":7,"max_cost_microusd":1,"max_duration_seconds":2}),
    );
    let turn = queue(&store, 0xcb41, true, 64, 60_000);
    let (context, _) = store.conversation_turn_context(turn).unwrap();
    assert_eq!(context.max_output_tokens, 7);
    assert_eq!(context.deadline_ms.as_i64(), 12_000);
    assert!(matches!(
        admit(&store, turn),
        Err(StoreError::BudgetExhausted { .. })
    ));
    no_chat_reservation(&store, turn);
    // A later revocation cannot be hidden by retained chat context.
    source_policy(
        &store,
        0xcb42,
        1,
        json!({"operation":"revoke","policy_id":"chat.source","version":1}),
    );
    assert!(admit(&store, turn).is_err());
    no_chat_reservation(&store, turn);
    clock.advance_ms(2000);
    assert!(admit(&store, turn).is_err());
    no_chat_reservation(&store, turn);
    store.shutdown().unwrap();
}

#[test]
fn t_v2_chat_active_source_revocation_releases_once_without_dispatch_then_new_turn_resumes() {
    let (store, _dir, _clock, _) = fixture(true, true);
    budgets(&store, 1_000_000);
    publish_source(
        &store,
        json!({
            "max_llm_calls":1,"max_output_tokens":7,
            "max_cost_microusd":1_000_000,"max_duration_seconds":2
        }),
    );
    let turn = queue(&store, 0xcb51, true, 64, 60_000);
    let admitted = admit(&store, turn).unwrap().unwrap();
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        1
    );
    for id in [GLOBAL, PROJECT_ACCOUNT, PROVIDER] {
        assert!(store.budget_account(id).unwrap().reserved_micros.as_u64() > 0);
    }
    source_policy(
        &store,
        0xcb52,
        1,
        json!({"operation":"revoke","policy_id":"chat.source","version":1}),
    );
    // Revocation invalidates the live action before any native request is bound.
    assert!(
        store
            .bind_conversation_request(turn, Sha256Digest::from_bytes(b"synthetic frozen request"))
            .is_err()
    );
    no_dispatch_or_assistant(&store, turn);
    store
        .finish_conversation_turn(
            turn,
            "source_role_model_policy_revoked_before_dispatch".into(),
        )
        .unwrap();
    assert!(
        store
            .finish_conversation_turn(turn, "duplicate finalization".into())
            .is_err()
    );
    assert!(admit(&store, turn).is_err());
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        0
    );
    for id in [GLOBAL, PROJECT_ACCOUNT, PROVIDER] {
        let account = store.budget_account(id).unwrap();
        assert_eq!(
            (account.reserved_micros, account.spent_micros),
            (MicrosAmount::ZERO, MicrosAmount::ZERO)
        );
    }
    // A project conversation has no relationship to that revoked agent policy.
    // It is explicitly requested anew; the revoked invocation is never retried.
    let next = queue(&store, 0xcb53, false, 7, 1000);
    let next_admitted = admit(&store, next).unwrap().unwrap();
    assert_ne!(
        admitted.context.invocation_id,
        next_admitted.context.invocation_id
    );
    assert!(admit(&store, next).is_err());
    assert_eq!(
        store
            .execution_pool_state(pool::POOL)
            .unwrap()
            .current_occupation,
        1
    );
    store.read_snapshot(move |db, _| {
        let (old_held, new_held, new_attempts): (i64, i64, i64) = db.query_row(
            "SELECT
             (SELECT COUNT(*) FROM capacity_reservations WHERE owner_type='agent_invocation' AND owner_id=?1 AND state IN ('held','reconciling')),
             (SELECT COUNT(*) FROM capacity_reservations WHERE owner_type='agent_invocation' AND owner_id=?2 AND state='held'),
             (SELECT COUNT(*) FROM invocation_attempts WHERE invocation_id=?2)",
            rusqlite::params![admitted.context.invocation_id.to_string(), next_admitted.context.invocation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        assert_eq!((old_held, new_held, new_attempts), (0, 1, 1));
        Ok(())
    }).unwrap();
    no_dispatch_or_assistant(&store, turn);
    no_dispatch_or_assistant(&store, next);
    store.shutdown().unwrap();
}
