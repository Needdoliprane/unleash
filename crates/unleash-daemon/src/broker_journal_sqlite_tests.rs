// SPDX-License-Identifier: Apache-2.0
//! REQ-SEC-002 / REQ-PERSIST-001 : le journal `SQLite` précède tout effet et interdit un second dispatch.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]
use super::SqliteBrokerJournal;
use crate::auth::{AuthenticatedSession, Capability};
use crate::git_ref_adoption::{apply_adoption_ref_cas, tests::GitFixture};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use unleash_action_broker::journal::PendingAuthorization;
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionExecutionFailure, ActionExecutionResult,
    ActionExecutorPort, ActionIntent, ActionProvenance, ActionReceipt, ActionSubject,
    AuthorityLayer, AuthorizationCause, AuthorizationDecision, AuthorizationEvaluation,
    AuthorizationOutcome, BoxFuture, BrokerAuditEvent, BrokerConfig, BrokerJournalEntry,
    BrokerJournalError, BrokerJournalPort, CallerIdentity, ConfigureGuardCommand,
    EffectiveAuthority, EffectsClass, GuardMode, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, NormalizedResourceRef, ResolvedSecret, RevokeSubjectCommand,
    ScopeKind, TypedSubjectRef, compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActionState, ActorId, AuthorityGeneration, AuthorizationEvaluationId, CommandId,
    DataLocality, DispatchId, Fence, IdGeneratorPort, LeaseId, LineageFence, MicrosAmount,
    ModelPolicy, ProviderProbeId, ReceiptId, ReconcileStrategy, RequestId, Revision, Sha256Digest,
    TimestampMs,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, ProviderTestLimits, ProviderTestPhase,
    ReasonCode, ReceiptState, worktrees::GitObjectId,
};
use unleash_store::{
    AcquireLeaseRequest, AggregateKind, BrokerPhaseRequest, CallerAuthority, CallerRole,
    CommandMutation, CommitCommandRequest, PolicyIsolationMode, PolicyScopeKind,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, ResourceLeaseRecord, SettingsPatch,
    SettingsScopeKind, StoreConfig, StoreError, UnleashStore,
};
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicGuardDouble, DeterministicIdGenerator, ManualClock,
    ManualClockTimer, SecretResolutionSpy, SimulatedExecutionFailure, TestIsolationProbe,
    local_test_dir,
};
use uuid::Uuid;

// T-F012-015 / REQ-MODEL-013 / REQ-MODEL-015
#[test]
fn t_f012_015_sqlite_journal_loads_the_exact_pending_generation_authorization() {
    let directory = local_test_dir("f012-sqlite-authorizing").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.clock = Arc::new(ManualClock::new(10_000));
    let store = Arc::new(UnleashStore::open(config).unwrap());
    // Keep the Store's synchronous operations and its last drop outside Tokio.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pending = prepare_pending_generation(&runtime, &store);
    let action = pending.intent.action_id;
    let before = store.inspect_broker_action(action).unwrap().unwrap();
    assert_eq!(before.state, ActionState::Authorizing);
    assert_eq!(before.evaluation_id, pending.evaluation.evaluation_id);
    assert!(before.dispatch_id.is_none());
    assert_eq!(broker_phase_count(&store, action), 1);

    let journal = SqliteBrokerJournal::for_store_test(Arc::clone(&store));
    let absent = ActionId::from_u128(0xf012_157f);
    assert!(
        runtime
            .block_on(journal.load_pending_authorization(absent))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        runtime.block_on(journal.load_pending_authorization(action)),
        Ok(Some(pending.clone())),
        "the new journal must load the prepared evaluation and its exact intention"
    );
    assert_eq!(store.inspect_broker_action(action).unwrap(), Some(before));
    assert_eq!(broker_phase_count(&store, action), 1);

    runtime
        .block_on(journal.append(&BrokerJournalEntry::Authorization {
            evaluation: pending.evaluation,
            cause: AuthorizationCause::Evaluation,
            intent: pending.intent,
            outcome: Err(ActionBrokerError::PolicyDenied {
                reason: "synthetic refusal".into(),
                limiting_authorities: vec![],
            }),
            retry_not_before_ms: None,
        }))
        .unwrap();
    let denied = store.inspect_broker_action(action).unwrap().unwrap();
    assert_eq!(denied.state, ActionState::Denied);
    assert!(denied.dispatch_id.is_none());
    assert_eq!(broker_phase_count(&store, action), 2);

    let rebuilt = SqliteBrokerJournal::for_store_test(Arc::clone(&store));
    assert!(
        runtime
            .block_on(rebuilt.load_pending_authorization(action))
            .is_err(),
        "a decided action is known and cannot be resumed as an absent action"
    );
    assert_eq!(store.inspect_broker_action(action).unwrap(), Some(denied));
    assert_eq!(broker_phase_count(&store, action), 2);
}

fn broker_phase_count(store: &UnleashStore, action: ActionId) -> i64 {
    store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT COUNT(*) FROM broker_phase_records WHERE action_id=?1",
                [action.to_string()],
                |row| row.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap()
}

fn prepare_pending_generation(
    runtime: &tokio::runtime::Runtime,
    store: &Arc<UnleashStore>,
) -> PendingAuthorization {
    let caller = CallerAuthority {
        actor_id: ActorId::new("user:sqlite-generation-fixture").unwrap(),
        role: CallerRole::HumanOperator,
    };
    let authority = store.active_authority_generation().unwrap();
    let profile_id = Uuid::from_u128(0xf012_0519);
    let envelope = |id, aggregate_id, command_type: &str, payload: Value| {
        let Value::Object(payload) = payload else {
            panic!("fixture payload must be an object");
        };
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation: authority,
            actor_ref: Some(caller.actor_id.to_string()),
            project_id: None,
            aggregate_id,
            expected_revision: Revision::INITIAL,
            command_type: command_type.into(),
            payload,
        }
    };
    let session = AuthenticatedSession {
        peer_creds: unleash_platform::PeerCredentials {
            uid: store.config().owner_uid,
            gid: 0,
            pid: None,
        },
        client_kind: ClientKind::Cli,
        actor_ref: caller.actor_id.to_string(),
        actor_id: caller.actor_id.clone(),
        capabilities: [Capability::Administer].into(),
        allowed_projects: None,
    };
    let configure = envelope(
        1,
        profile_id,
        "SetProviderProfile",
        json!({
            "provider_kind":"ollama", "dialect":{"kind":"ollama_chat","version":1},
            "endpoint":"http://127.0.0.1:11434", "model":"inert-fixture", "locality":"local_only",
            "server_management":"unleash_managed", "auth":{"kind":"none"},
            "declared_capabilities":["text"],
            "limits":{"max_inflight":1,"connect_timeout_ms":1000,"queue_timeout_ms":1000,
                "load_timeout_ms":5000,"first_token_timeout_ms":2000,"generation_timeout_ms":2000},
            "pricing":{"kind":"none_local"},
        }),
    );
    runtime
        .block_on(crate::provider_profile_service::commit(
            Arc::clone(store),
            session,
            configure,
        ))
        .unwrap();

    let limits = ProviderTestLimits::new(5_000, 1, 1, MicrosAmount::ZERO);
    let grant = ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
        principal_id: caller.actor_id.clone(),
        profile_id,
        profile_version: 1,
        phase: ProviderTestPhase::GenerationProbe,
        locality: DataLocality::LocalOnly,
        capability_set: vec!["text".into()],
        limits: limits.clone(),
        expires_at_ms: TimestampMs::new(store.config().clock.now_ms().as_i64() + 60_000),
    });
    let mandate = store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope: envelope(
                2,
                authority.as_uuid(),
                "SetPolicy",
                json!({
                    "scope_kind":"global", "scope_id":"global", "isolation_mode":"standard",
                    "policy_version":"fixture", "reason":"synthetic generation",
                    "provider_probe_mandate":grant,
                }),
            ),
            target_aggregate: AggregateKind::SecurityPolicy,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetPolicyWithProviderProbeMandate {
                scope_kind: PolicyScopeKind::Global,
                scope_id: "global".into(),
                isolation_mode: PolicyIsolationMode::Standard,
                policy_version: "fixture".into(),
                reason: "synthetic generation".into(),
                caller: caller.clone(),
                mandate: grant,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap()
        .receipt()
        .receipt_id;
    let command = envelope(
        3,
        Uuid::from_u128(0xf012_051a),
        "TestProviderProfile",
        json!({
            "profile_id":profile_id,"profile_version":1,"phase":"generation_probe",
            "locality":"local_only","capability_set":["text"],"limits":limits,"mandate_ref":mandate,
        }),
    );
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    commit_generation_authorizing(store, &caller, &command)
}

fn commit_generation_authorizing(
    store: &UnleashStore,
    caller: &CallerAuthority,
    command: &CommandEnvelope,
) -> PendingAuthorization {
    let record = store
        .inspect_provider_probe(ProviderProbeId::from_uuid(command.aggregate_id))
        .unwrap()
        .unwrap();
    let context = &record.context;
    let pending = PendingAuthorization {
        evaluation: AuthorizationEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_u128(0xf012_1500),
            previous_evaluation_id: None,
        },
        intent: ActionIntent {
            action_id: context.action_id,
            subject: ActionSubject::new_control_plane(
                context.principal_id.clone(),
                format!("receipt:{}", context.command_receipt_id),
            )
            .unwrap(),
            project_id: context.project_id,
            verb: unleash_store::PROVIDER_PROBE_VERB.into(),
            resource_refs: serde_json::from_value(record.resource_refs()).unwrap(),
            payload_digest: record.payload_digest(),
            reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
            effects_class: EffectsClass::ModelDispatch,
            scope_revision: context.scope_revision,
            policy_revision: context.policy_revision,
            lineage_fence: LineageFence::new(
                context.authority_generation,
                context.daemon_epoch,
                Fence::ZERO,
            ),
            action_deadline: context.deadline,
            isolation_requirements: IsolationRequirements::standard_unconfined(),
            secret_refs: vec![],
            provenance: ActionProvenance::EngineInternal,
        },
    };
    let (evaluation, _, phase) = super::project(&BrokerJournalEntry::Authorizing {
        evaluation: pending.evaluation.clone(),
        intent: pending.intent.clone(),
    })
    .unwrap();
    let committed = store
        .commit_provider_generation_authorizing(command, caller, |current, isolation| {
            assert_eq!(current, &record);
            assert_eq!(isolation, PolicyIsolationMode::Standard);
            Ok(BrokerPhaseRequest {
                authority_generation: context.authority_generation,
                expected_revision: Revision::INITIAL,
                evaluation,
                phase,
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(committed.action_id, context.action_id);
    pending
}

#[derive(Default)]
struct PauseAfterIntent {
    armed: AtomicBool,
    fail_after_commit: AtomicBool,
    entered: tokio::sync::Notify,
    released: std::sync::Mutex<bool>,
    condvar: std::sync::Condvar,
}

impl unleash_store::CutpointObserver for PauseAfterIntent {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), StoreError> {
        if point == unleash_store::StoreCutpoint::C3AfterBrokerIntentCommit
            && self.fail_after_commit.swap(false, Ordering::SeqCst)
        {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C3".into(),
                message: "test".into(),
            });
        }
        if point == unleash_store::StoreCutpoint::C3AfterBrokerIntentCommit
            && self.armed.swap(false, Ordering::SeqCst)
        {
            self.entered.notify_one();
            let mut released = self.released.lock().unwrap();
            while !*released {
                released = self.condvar.wait(released).unwrap();
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn daemon_publishes_the_committed_broker_cursor_to_live_ipc() {
    use crate::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
    use std::os::unix::fs::PermissionsExt;
    use unleash_client::{ClientConfig, UnleashClient};
    use unleash_domain::{CommandId, Sequence};
    use unleash_protocol::{
        ClientKind, QueryEnvelope, SubscribeEventsFrame, SubscribeEventsRequest,
    };

    let rdv = local_test_dir("m1-broker-events-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-broker-events-data").unwrap();
    let pause = Arc::new(PauseAfterIntent::default());
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        shutdown_drain_timeout: Duration::from_millis(200),
        store_overrides: crate::StoreOverrides {
            cutpoints: Some(pause.clone()),
            ..Default::default()
        },
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg.clone()).await.unwrap()
    else {
        panic!("daemon attendu");
    };
    let runtime = handle.test_runtime_state();
    let store = Arc::clone(&runtime.store);
    let generation = runtime.authority_generation;
    let cause = tokio::task::spawn_blocking(move || {
        store.register_principal("p-sys", "system", "p-sys").unwrap();
        let actor = ActorId::new("p-sys").unwrap();
        let payload = serde_json::json!({"scope_kind":"user", "scope_id":"default", "patch":{"confirm_retention_shortening":false}});
        store.commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion, request_id: RequestId::from_u128(71),
                command_id: CommandId::from_u128(72), authority_generation: generation,
                actor_ref: None, project_id: None, aggregate_id: generation.as_uuid(),
                expected_revision: Revision::INITIAL, command_type: "SetSettings".into(),
                payload: payload.as_object().unwrap().clone(),
            },
            target_aggregate: AggregateKind::Settings, operation_id: None, receipt_state: ReceiptState::Accepted,
            result_ref: None, retention_days_override: None, fence_assertion: None,
            mutation: CommandMutation::SetSettings {
                scope_kind: SettingsScopeKind::User, scope_id: "default".into(),
                caller: CallerAuthority { actor_id: actor, role: CallerRole::PolicyAdmin },
                patch: SettingsPatch::default(),
            },
            events: Vec::new(), capacity_reservations: Vec::new(), budget_reservations: Vec::new(),
        }).unwrap().receipt().clone()
    }).await.unwrap();
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "broker-events-test",
    ))
    .await
    .unwrap();
    let reserved_backup = unleash_domain::BackupId::from_u128(800);
    let store = Arc::clone(&runtime.store);
    tokio::task::spawn_blocking(move || {
        let actor = ActorId::new("p-sys").unwrap();
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor,
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(801),
                    command_id: CommandId::from_u128(802),
                    authority_generation: generation,
                    actor_ref: None,
                    project_id: None,
                    aggregate_id: reserved_backup.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "RequestBackup".into(),
                    payload: serde_json::Map::new(),
                },
                target_aggregate: AggregateKind::BackupJob,
                operation_id: None,
                receipt_state: ReceiptState::Accepted,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::RequestBackup {
                    backup_id: reserved_backup,
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
    })
    .await
    .unwrap();
    let response = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(803),
            query_type: "GetBackupManifest".into(),
            project_id: None,
            payload: serde_json::json!({"backup_id":reserved_backup})
                .as_object()
                .unwrap()
                .clone(),
        })
        .await
        .unwrap();
    assert_eq!(response.result["backup_id"], reserved_backup.to_string());
    assert_eq!(response.result["state"], "reserved");
    assert!(response.result["manifest"].is_null());
    assert!(response.result["manifest_digest"].is_null());
    assert!(response.watermark.is_some());
    let mut stream = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: cause.event_cursor.stream_id,
            after_sequence: Sequence::new(cause.event_cursor.sequence.as_u64() - 1),
            project_id: None,
            aggregate_id: None,
            batch_limit: 16,
        })
        .await
        .unwrap();
    let initial = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next_frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(initial, SubscribeEventsFrame::Events { events, .. } if events.iter().any(|e| e.sequence == cause.event_cursor.sequence))
    );
    let (evaluation, mut intent) = super::tests::fixture();
    intent.subject = ActionSubject::new_control_plane(
        ActorId::new("p-sys").unwrap(),
        format!("receipt:{}", cause.receipt_id),
    )
    .unwrap();
    intent.lineage_fence = LineageFence::new(generation, runtime.daemon_epoch, Fence::ZERO);
    intent.action_deadline = TimestampMs::new(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
            + 60_000,
    );
    let action_id = intent.action_id;
    let journal = SqliteBrokerJournal::new(&runtime);
    journal
        .append(&BrokerJournalEntry::Authorizing { evaluation, intent })
        .await
        .unwrap();
    let expected_sequence = {
        let store = Arc::clone(&runtime.store);
        tokio::task::spawn_blocking(move || store.read_snapshot(|conn, _| {
            conn.query_row("SELECT sequence FROM events WHERE aggregate_id=?1 AND event_type='ActionAuthorizationRequested'",
                [action_id.to_string()], |r| r.get::<_, i64>(0))
                .map_err(StoreError::from_rusqlite)
        })).await.unwrap().unwrap()
    };
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next_frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(frame, SubscribeEventsFrame::Events { events, .. } if events.iter().any(|e|
        e.event_type == "ActionAuthorizationRequested" && e.sequence.as_u64() == u64::try_from(expected_sequence).unwrap()))
    );
    // Annulation après commit C3 et avant accusé : le worker détaché doit
    // encore publier le curseur réellement engagé à l'abonné actif.
    let (mut evaluation, mut cancelled_intent) = super::tests::fixture();
    evaluation.evaluation_id = unleash_domain::AuthorizationEvaluationId::from_u128(501);
    cancelled_intent.action_id = unleash_domain::ActionId::from_u128(500);
    cancelled_intent.subject = ActionSubject::new_control_plane(
        ActorId::new("p-sys").unwrap(),
        format!("receipt:{}", cause.receipt_id),
    )
    .unwrap();
    cancelled_intent.lineage_fence =
        LineageFence::new(generation, runtime.daemon_epoch, Fence::ZERO);
    cancelled_intent.action_deadline = TimestampMs::new(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
            + 60_000,
    );
    let cancelled_id = cancelled_intent.action_id;
    pause.armed.store(true, Ordering::SeqCst);
    let journal = Arc::new(journal);
    let publisher = Arc::clone(&journal);
    let caller = tokio::spawn(async move {
        publisher
            .append(&BrokerJournalEntry::Authorizing {
                evaluation,
                intent: cancelled_intent,
            })
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), pause.entered.notified())
        .await
        .unwrap();
    caller.abort();
    *pause.released.lock().unwrap() = true;
    pause.condvar.notify_one();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next_frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let cancelled_sequence = {
        let store = Arc::clone(&runtime.store);
        tokio::task::spawn_blocking(move || store.read_snapshot(|conn, _| {
            conn.query_row("SELECT sequence FROM events WHERE aggregate_id=?1 AND event_type='ActionAuthorizationRequested'",
                [cancelled_id.to_string()], |r| r.get::<_, i64>(0))
                .map_err(StoreError::from_rusqlite)
        })).await.unwrap().unwrap()
    };
    assert!(
        matches!(frame, SubscribeEventsFrame::Events { events, .. } if events.iter().any(|e|
        e.event_type == "ActionAuthorizationRequested" && e.sequence.as_u64() == u64::try_from(cancelled_sequence).unwrap()))
    );
    // C3 renvoie une erreur APRÈS commit : aucune confirmation de succès,
    // mais l'abonné doit recevoir le curseur relu dans la base.
    let (mut evaluation, mut uncertain) = super::tests::fixture();
    evaluation.evaluation_id = unleash_domain::AuthorizationEvaluationId::from_u128(601);
    uncertain.action_id = unleash_domain::ActionId::from_u128(600);
    uncertain.subject = ActionSubject::new_control_plane(
        ActorId::new("p-sys").unwrap(),
        format!("receipt:{}", cause.receipt_id),
    )
    .unwrap();
    uncertain.lineage_fence = LineageFence::new(generation, runtime.daemon_epoch, Fence::ZERO);
    uncertain.action_deadline = TimestampMs::new(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
            + 60_000,
    );
    let uncertain_id = uncertain.action_id;
    pause.fail_after_commit.store(true, Ordering::SeqCst);
    assert!(
        journal
            .append(&BrokerJournalEntry::Authorizing {
                evaluation,
                intent: uncertain
            })
            .await
            .is_err()
    );
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next_frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let uncertain_sequence = {
        let store = Arc::clone(&runtime.store);
        tokio::task::spawn_blocking(move || store.read_snapshot(|conn, _| {
            conn.query_row("SELECT sequence FROM events WHERE aggregate_id=?1 AND event_type='ActionAuthorizationRequested'",
                [uncertain_id.to_string()], |r| r.get::<_, i64>(0)).map_err(StoreError::from_rusqlite)
        })).await.unwrap().unwrap()
    };
    assert!(
        matches!(frame, SubscribeEventsFrame::Events { events, .. } if events.iter().any(|e|
        e.event_type == "ActionAuthorizationRequested" && e.sequence.as_u64() == u64::try_from(uncertain_sequence).unwrap()))
    );
    // Un travail bloqué après commit empêche la libération du verrou d'autorité.
    *pause.released.lock().unwrap() = false;
    pause.armed.store(true, Ordering::SeqCst);
    let (mut evaluation, mut pending) = super::tests::fixture();
    evaluation.evaluation_id = unleash_domain::AuthorizationEvaluationId::from_u128(701);
    pending.action_id = unleash_domain::ActionId::from_u128(700);
    pending.subject = ActionSubject::new_control_plane(
        ActorId::new("p-sys").unwrap(),
        format!("receipt:{}", cause.receipt_id),
    )
    .unwrap();
    pending.lineage_fence = LineageFence::new(generation, runtime.daemon_epoch, Fence::ZERO);
    pending.action_deadline = TimestampMs::new(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
            + 60_000,
    );
    let publisher = Arc::clone(&journal);
    let pending_task = tokio::spawn(async move {
        publisher
            .append(&BrokerJournalEntry::Authorizing {
                evaluation,
                intent: pending,
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), pause.entered.notified())
        .await
        .unwrap();
    assert!(handle.shutdown_graceful("busy test").await.is_err());
    assert!(matches!(
        UnleashDaemon::start(cfg.clone()).await,
        Err(crate::DaemonError::DaemonAlreadyRunning { .. }
            | crate::DaemonError::AuthorityAlreadyActive { .. })
    ));
    *pause.released.lock().unwrap() = true;
    pause.condvar.notify_one();
    pending_task.await.unwrap().unwrap();
    drop(journal);
    drop(stream);
    drop(client);
    drop(runtime);
    handle.shutdown_graceful("test").await.unwrap();
    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("redémarrage attendu");
    };
    restarted.shutdown_graceful("test").await.unwrap();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Loss {
    None,
    BeforeDispatch,
    AfterDispatch,
    AfterObservation,
}
struct FaultJournal {
    inner: Arc<SqliteBrokerJournal>,
    loss: Loss,
    fired: AtomicBool,
    dispatch: Mutex<Option<BrokerJournalEntry>>,
}
impl BrokerJournalPort for FaultJournal {
    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            if matches!(entry, BrokerJournalEntry::Dispatch { .. }) {
                *self.dispatch.lock().unwrap() = Some(entry.clone());
                if self.loss == Loss::BeforeDispatch && !self.fired.swap(true, Ordering::SeqCst) {
                    return Err(BrokerJournalError);
                }
            }
            self.inner.append(entry).await?;
            if ((self.loss == Loss::AfterDispatch
                && matches!(entry, BrokerJournalEntry::Dispatch { .. }))
                || (self.loss == Loss::AfterObservation
                    && matches!(entry, BrokerJournalEntry::Observation { .. })))
                && !self.fired.swap(true, Ordering::SeqCst)
            {
                return Err(BrokerJournalError);
            }
            Ok(())
        })
    }
}
struct LedgerCheckingExecutor {
    store: Arc<UnleashStore>,
    effects: Arc<AtomicUsize>,
}
impl ActionExecutorPort for LedgerCheckingExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        _decision: &'a AuthorizationDecision,
        _secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            let store = Arc::clone(&self.store);
            let action_id = intent.action_id;
            let (state, dispatch_count, events) = tokio::task::spawn_blocking(move || store.read_snapshot(|conn, _| {
                let state: String = conn.query_row("SELECT state FROM actions WHERE action_id=?1", [action_id.to_string()], |r| r.get(0)).map_err(StoreError::from_rusqlite)?;
                let count: i64 = conn.query_row("SELECT COUNT(*) FROM action_dispatches WHERE action_id=?1 AND dispatch_id=?2", rusqlite::params![action_id.to_string(), dispatch_id.to_string()], |r| r.get(0)).map_err(StoreError::from_rusqlite)?;
                let mut stmt = conn.prepare("SELECT event_type FROM events WHERE aggregate_id=?1 ORDER BY sequence").map_err(StoreError::from_rusqlite)?;
                let rows = stmt.query_map([action_id.to_string()], |r| r.get::<_, String>(0)).map_err(StoreError::from_rusqlite)?;
                let mut events = Vec::new(); for row in rows { events.push(row.map_err(StoreError::from_rusqlite)?); }
                Ok((state,count,events))
            })).await.unwrap().unwrap();
            assert_eq!(state, "dispatching");
            assert_eq!(dispatch_count, 1);
            let required = [
                "ActionAuthorizationRequested",
                "ActionAuthorized",
                "ActionDispatchCommitted",
            ];
            let mut reached = 0;
            for event in &events {
                if required
                    .get(reached)
                    .is_some_and(|name| *name == event.as_str())
                {
                    reached += 1;
                }
            }
            assert_eq!(reached, required.len());
            self.effects.fetch_add(1, Ordering::SeqCst);
            Ok(ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: Sha256Digest::from_bytes(b"benign-local-result"),
                observed_at_ms: TimestampMs::new(1_767_225_601_000),
            })
        })
    }
}

#[tokio::test]
async fn sqlite_journal_commits_before_effect_and_restart_never_duplicates_dispatch() {
    for loss in [
        Loss::None,
        Loss::BeforeDispatch,
        Loss::AfterDispatch,
        Loss::AfterObservation,
    ] {
        run_case(loss).await;
    }
}

fn commit_settings_cause(
    store: &UnleashStore,
    authority_generation: AuthorityGeneration,
    request_id: RequestId,
    command_id: CommandId,
) -> ReceiptId {
    let actor = ActorId::new("p-sys").unwrap();
    let payload = serde_json::json!({
        "scope_kind": "user",
        "scope_id": "default",
        "patch": {"confirm_retention_shortening": false}
    });
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id,
                command_id,
                authority_generation,
                actor_ref: None,
                project_id: None,
                aggregate_id: authority_generation.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "SetSettings".into(),
                payload: payload.as_object().unwrap().clone(),
            },
            target_aggregate: AggregateKind::Settings,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetSettings {
                scope_kind: SettingsScopeKind::User,
                scope_id: "default".into(),
                caller: CallerAuthority {
                    actor_id: actor,
                    role: CallerRole::PolicyAdmin,
                },
                patch: SettingsPatch::default(),
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap()
        .receipt()
        .receipt_id
}

fn git_fixture_authority(repo: &Path, scope_revision: Revision, verb: &str) -> EffectiveAuthority {
    compute_effective_authority(
        None,
        Revision::INITIAL,
        scope_revision,
        &[AuthorityLayer {
            layer_name: "git-fixture".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::GitLocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([verb.into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![repo.to_path_buf()]),
            allowed_network_hosts: Some(BTreeSet::new()),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

const GIT_VERB: &str = "git.update_ref";
const GIT_TARGET: &str = "refs/heads/integration-fixture";

struct GitJournalFixture {
    store: Arc<UnleashStore>,
    clock: Arc<ManualClock>,
    ids: Arc<DeterministicIdGenerator>,
    authority: EffectiveAuthority,
    intent: ActionIntent,
}

async fn open_git_journal_fixture(root: &Path, seed: u64) -> GitJournalFixture {
    open_git_journal_fixture_with_repo(root, seed, None).await
}

async fn open_git_journal_fixture_with_repo(
    root: &Path,
    seed: u64,
    repo: Option<PathBuf>,
) -> GitJournalFixture {
    let synthetic_repo = root.join("synthetic-repository");
    let clock = Arc::new(ManualClock::default());
    let ids = Arc::new(DeterministicIdGenerator::new(seed));
    let mut config = StoreConfig::new(root);
    config.clock = clock.clone();
    config.id_generator = ids.clone();
    let (store, fence, cause_receipt, repo) = tokio::task::spawn_blocking(move || {
        let repo = repo.unwrap_or_else(|| {
            std::fs::create_dir(&synthetic_repo).unwrap();
            synthetic_repo
        });
        let store = UnleashStore::open(config).unwrap();
        let row = store.daemon_state().unwrap();
        let fence = LineageFence::new(row.authority_generation, row.daemon_epoch, Fence::ZERO);
        store
            .register_principal("p-sys", "system", "p-sys")
            .unwrap();
        let cause = commit_settings_cause(
            &store,
            row.authority_generation,
            RequestId::from_u128(0xf010_0091),
            CommandId::from_u128(0xf010_0092),
        );
        (store, fence, cause, repo.canonicalize().unwrap())
    })
    .await
    .unwrap();
    let scope_revision = Revision::new(1);
    let authority = git_fixture_authority(&repo, scope_revision, GIT_VERB);
    let payload = serde_json::json!({"ref": GIT_TARGET});
    let intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_control_plane(
            ActorId::new("p-sys").unwrap(),
            format!("receipt:{cause_receipt}"),
        )
        .unwrap(),
        project_id: None,
        verb: GIT_VERB.into(),
        resource_refs: vec![NormalizedResourceRef::GitRef {
            repo,
            ref_name: GIT_TARGET.into(),
        }],
        payload_digest: ActionIntent::compute_payload_digest(&payload).unwrap(),
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::GitLocalWrite,
        scope_revision,
        policy_revision: Revision::INITIAL,
        lineage_fence: fence,
        action_deadline: TimestampMs::new(clock.utc_ms() + 60_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    GitJournalFixture {
        store: Arc::new(store),
        clock,
        ids,
        authority,
        intent,
    }
}

impl GitJournalFixture {
    fn broker(
        &self,
        fence: LineageFence,
        executor: Arc<BrokerExecutionSpy>,
        journal: Arc<dyn BrokerJournalPort>,
    ) -> ActionBroker {
        ActionBroker::new(
            self.clock.clone(),
            self.clock.clone(),
            Arc::new(ManualClockTimer::new(self.clock.as_ref().clone())),
            self.ids.clone(),
            Arc::new(TestIsolationProbe::standard_available()),
            executor,
            Arc::new(LocalAuthorityFallbackPolicy::default()),
            BrokerConfig::for_test(fence),
            journal,
        )
    }
}

// Le port du broker efface l'erreur du Store. Conserver le refus typé du dispatch
// examiné avant de le remettre au broker. Les autres phases suivent le journal habituel.
struct GitLeaseJournal {
    sqlite: SqliteBrokerJournal,
    watched_action: ActionId,
    rejected_stale_fence: AtomicBool,
}

impl BrokerJournalPort for GitLeaseJournal {
    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        if !matches!(entry, BrokerJournalEntry::Dispatch { intent, .. }
            if intent.action_id == self.watched_action)
        {
            return self.sqlite.append(entry);
        }
        Box::pin(async move {
            let (evaluation, intent, phase) = self.sqlite.project_entry(entry)?;
            let store = Arc::clone(&self.sqlite.store);
            let result = tokio::task::spawn_blocking(move || {
                let action = store
                    .inspect_broker_action(intent.action_id)?
                    .expect("action autorisée avant le dispatch");
                store.commit_broker_phase(BrokerPhaseRequest {
                    authority_generation: intent.lineage_fence.authority_generation,
                    expected_revision: action.revision,
                    evaluation,
                    phase,
                })
            })
            .await
            .unwrap();
            self.rejected_stale_fence.store(
                matches!(&result, Err(StoreError::StaleFence { .. })),
                Ordering::SeqCst,
            );
            result.map(|_| ()).map_err(|_| BrokerJournalError)
        })
    }
}

fn git_lease_fence(lease: &ResourceLeaseRecord) -> LineageFence {
    LineageFence::new(lease.authority_generation, lease.daemon_epoch, lease.fence)
}

async fn acquire_git_fixture_lease(
    store: &Arc<UnleashStore>,
    intent: &ActionIntent,
    release: Option<LeaseId>,
    ttl_ms: i64,
) -> ResourceLeaseRecord {
    let [target] = intent.resource_refs.as_slice() else {
        panic!("une seule ref de fixture attendue");
    };
    let request = AcquireLeaseRequest {
        resource_kind: "git_ref".into(),
        resource_key: target.as_sanitized_label(),
        owner_type: "action".into(),
        owner_id: intent.action_id.to_string(),
        ttl_ms,
    };
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        if let Some(lease_id) = release {
            store.release_lease(lease_id).unwrap();
        }
        store.acquire_lease(request).unwrap()
    })
    .await
    .unwrap()
}

// T-F010-006 / REQ-GIT-005, REQ-GIT-006 — le writer revalide le bail au dispatch.
#[test]
fn t_f010_006_dispatch_requires_current_ref_lease() {
    let dir = local_test_dir("f010-dispatch-lease").unwrap();
    // La fermeture du writer est bloquante. La fixture survit au runtime même en cas de panique.
    let fixture;
    let (released_action, lease, receipt) = {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        fixture = runtime.block_on(open_git_journal_fixture(dir.path(), 0xf010_0006));
        runtime.block_on(dispatch_after_ref_lease_reassignment(&fixture))
    };
    let reopened = Arc::try_unwrap(fixture.store)
        .unwrap()
        .restart_same_lineage()
        .unwrap();
    assert_reopened_ref_dispatch(&reopened, Some(released_action), &lease, &receipt);
}

// T-F010-006 / REQ-GIT-005, REQ-GIT-006. Le fence reste courant à la borne du bail.
#[test]
fn t_f010_006_expired_ref_lease_blocks_dispatch() {
    let dir = local_test_dir("f010-lease-expiry").unwrap();
    let fixture;
    let lease = {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        fixture = runtime.block_on(open_git_journal_fixture(dir.path(), 0xf010_0016));
        runtime.block_on(dispatch_at_ref_lease_expiry(&fixture))
    };
    let store = Arc::try_unwrap(fixture.store).unwrap();
    assert_expired_ref_dispatch_absent(&store, fixture.intent.action_id, &lease);
    store.shutdown().unwrap();
}

async fn dispatch_at_ref_lease_expiry(fixture: &GitJournalFixture) -> ResourceLeaseRecord {
    const TTL_MS: i64 = 1_000;
    let mut intent = fixture.intent.clone();
    let lease = acquire_git_fixture_lease(&fixture.store, &intent, None, TTL_MS).await;
    let fence = git_lease_fence(&lease);
    intent.lineage_fence = fence;
    let journal = Arc::new(GitLeaseJournal {
        sqlite: SqliteBrokerJournal::for_store_test(Arc::clone(&fixture.store)),
        watched_action: intent.action_id,
        rejected_stale_fence: AtomicBool::new(false),
    });
    let spy = Arc::new(BrokerExecutionSpy::new());
    let broker = fixture.broker(fence, spy.clone(), journal.clone());
    let action_deadline = intent.action_deadline;
    let AuthorizationOutcome::Authorized(decision) = broker
        .authorize_action(intent, &fixture.authority)
        .await
        .unwrap()
    else {
        panic!("autorisation attendue avant l'échéance du bail");
    };
    assert!(lease.expires_at_ms < action_deadline);
    assert!(
        decision
            .expiry
            .is_none_or(|expiry| lease.expires_at_ms < expiry)
    );
    assert_eq!(
        lease.expires_at_ms.as_i64(),
        fixture.clock.utc_ms() + TTL_MS
    );
    fixture.clock.advance_ms(u64::try_from(TTL_MS).unwrap());
    assert_eq!(fixture.clock.utc_ms(), lease.expires_at_ms.as_i64());

    let secrets = SecretResolutionSpy::in_memory();
    let outcome = broker
        .execute_authorized(
            decision.action_id,
            &decision.decision_ref,
            fence,
            &fixture.authority,
            spy.as_ref(),
            &secrets,
        )
        .await;
    assert!(outcome.is_err());
    assert!(
        journal.rejected_stale_fence.load(Ordering::SeqCst),
        "le writer doit rendre StaleFence à l'échéance exacte du bail"
    );
    spy.assert_zero_dispatches();
    lease
}

fn assert_expired_ref_dispatch_absent(
    store: &UnleashStore,
    action_id: ActionId,
    lease: &ResourceLeaseRecord,
) {
    let daemon = store.daemon_state().unwrap();
    assert_eq!(daemon.authority_generation, lease.authority_generation);
    assert_eq!(daemon.daemon_epoch, lease.daemon_epoch);
    assert_eq!(daemon.boot_identity, lease.boot_identity);
    let action = store.inspect_broker_action(action_id).unwrap().unwrap();
    assert_eq!(action.state, ActionState::Authorized);
    assert_eq!(action.fence, git_lease_fence(lease));
    assert_eq!(action.dispatch_id, None);
    let (state, expires_at, marker_count, broker_count, event_count) = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT l.state, l.expires_at_ms,
                    (SELECT COUNT(*) FROM action_dispatches WHERE action_id=a.action_id),
                    (SELECT COUNT(*) FROM broker_dispatches WHERE action_id=a.action_id),
                    (SELECT COUNT(*) FROM events WHERE aggregate_id=a.action_id
                         AND event_type='ActionDispatchCommitted')
                 FROM actions a JOIN resource_leases l ON l.lease_id=a.resource_lease_id
                 JOIN resource_fences f ON f.authority_generation=l.authority_generation
                    AND f.resource_kind=l.resource_kind AND f.resource_key=l.resource_key
                    AND f.last_fence=l.fence
                 WHERE a.action_id=?1 AND l.lease_id=?2 AND l.owner_type='action'
                    AND l.owner_id=a.action_id AND l.fence=a.fence",
                rusqlite::params![action_id.to_string(), lease.lease_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    assert_eq!(state, "held");
    assert_eq!(expires_at, lease.expires_at_ms.as_i64());
    assert_eq!((marker_count, broker_count, event_count), (0, 0, 0));
}

async fn dispatch_after_ref_lease_reassignment(
    fixture: &GitJournalFixture,
) -> (ActionId, ResourceLeaseRecord, ActionReceipt) {
    let mut action_a = fixture.intent.clone();
    let mut action_b = fixture.intent.clone();
    action_b.action_id = fixture.ids.new_action_id();
    let lease_a = acquire_git_fixture_lease(&fixture.store, &action_a, None, 60_000).await;
    let fence_a = git_lease_fence(&lease_a);
    action_a.lineage_fence = fence_a;
    let journal = Arc::new(GitLeaseJournal {
        sqlite: SqliteBrokerJournal::for_store_test(Arc::clone(&fixture.store)),
        watched_action: action_a.action_id,
        rejected_stale_fence: AtomicBool::new(false),
    });
    let spy = Arc::new(BrokerExecutionSpy::new());
    let broker = fixture.broker(fence_a, spy.clone(), journal.clone());
    let AuthorizationOutcome::Authorized(decision_a) = broker
        .authorize_action(action_a, &fixture.authority)
        .await
        .expect("le writer doit accepter le fence du bail courant avant sa libération")
    else {
        panic!("autorisation du détenteur A attendue");
    };
    let lease_b =
        acquire_git_fixture_lease(&fixture.store, &action_b, Some(lease_a.lease_id), 60_000).await;
    assert!(lease_b.fence > lease_a.fence);
    // Le broker de A conserve sa vue antérieure. Seul le writer connaît la réattribution.
    let secrets = SecretResolutionSpy::in_memory();
    let stale = broker
        .execute_authorized(
            decision_a.action_id,
            &decision_a.decision_ref,
            fence_a,
            &fixture.authority,
            spy.as_ref(),
            &secrets,
        )
        .await;
    assert!(stale.is_err());
    assert!(
        journal.rejected_stale_fence.load(Ordering::SeqCst),
        "le dispatch de A doit rendre StaleFence dans le writer"
    );
    spy.assert_zero_dispatches();

    let fence_b = git_lease_fence(&lease_b);
    action_b.lineage_fence = fence_b;
    broker.set_current_fence(fence_b);
    let AuthorizationOutcome::Authorized(decision_b) = broker
        .authorize_action(action_b, &fixture.authority)
        .await
        .unwrap()
    else {
        panic!("autorisation du détenteur B attendue");
    };
    let receipt = broker
        .execute_authorized(
            decision_b.action_id,
            &decision_b.decision_ref,
            fence_b,
            &fixture.authority,
            spy.as_ref(),
            &secrets,
        )
        .await
        .expect("le bail B courant doit autoriser le dispatch");
    let dispatches = spy.dispatches();
    let [dispatch] = dispatches.as_slice() else {
        panic!("un seul dispatch physique attendu");
    };
    assert_eq!(dispatch.action_id, decision_b.action_id);
    assert_eq!(dispatch.dispatch_id, receipt.dispatch_id);
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    assert_eq!(
        receipt.output_digest,
        Some(Sha256Digest::from_bytes(GIT_VERB.as_bytes()))
    );
    (decision_a.action_id, lease_b, receipt)
}

fn assert_reopened_ref_dispatch(
    store: &UnleashStore,
    released_action: Option<ActionId>,
    lease: &ResourceLeaseRecord,
    receipt: &ActionReceipt,
) -> serde_json::Value {
    let current = store
        .inspect_broker_action(receipt.action_id)
        .unwrap()
        .unwrap();
    assert_eq!(current.state, receipt.state);
    assert_eq!(current.dispatch_id, Some(receipt.dispatch_id));
    assert_eq!(current.fence, git_lease_fence(lease));
    let rows = store
        .read_snapshot(|conn, _| {
            let mut query = conn.prepare(
                "SELECT d.action_id, a.resource_lease_id, d.dispatch_id, p.phase_json
                 FROM action_dispatches d JOIN actions a ON a.action_id=d.action_id
                 LEFT JOIN broker_phase_records p ON p.action_id=a.action_id
                      AND p.phase_key LIKE 'observation:%'
                 WHERE a.action_id IN (?1,?2)",
            )?;
            let rows = query.query_map(
                [
                    released_action.map(|id| id.to_string()),
                    Some(receipt.action_id.to_string()),
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    let [(action_id, lease_id, dispatch_id, observation)] = rows.as_slice() else {
        panic!("un seul dispatch durable avec son observation est attendu");
    };
    assert_eq!(action_id, &receipt.action_id.to_string());
    assert_eq!(lease_id.as_ref(), Some(&lease.lease_id.to_string()));
    assert_eq!(dispatch_id, &receipt.dispatch_id.to_string());
    let phase: serde_json::Value = serde_json::from_str(observation.as_deref().unwrap()).unwrap();
    assert_eq!(
        phase.pointer("/phase/receipt"),
        Some(&serde_json::json!(receipt))
    );
    phase
}

struct GitTargetMovedExecutor {
    store: Arc<UnleashStore>,
    repo: PathBuf,
    old_oid: GitObjectId,
    new_oid: GitObjectId,
}

impl GitTargetMovedExecutor {
    fn payload_digest(&self) -> Sha256Digest {
        let payload = serde_json::json!({
            "ref": GIT_TARGET,
            "old_oid": self.old_oid,
            "new_oid": self.new_oid,
        });
        ActionIntent::compute_payload_digest(&payload).unwrap()
    }
}

impl ActionExecutorPort for GitTargetMovedExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            let [NormalizedResourceRef::GitRef { repo, ref_name }] =
                intent.resource_refs.as_slice()
            else {
                panic!("une seule ref Git doit être autorisée");
            };
            assert_eq!(repo, &self.repo);
            assert_eq!(ref_name, GIT_TARGET);
            assert_eq!(intent.verb, GIT_VERB);
            assert_eq!(intent.effects_class, EffectsClass::GitLocalWrite);
            assert_eq!(intent.payload_digest, self.payload_digest());
            assert_eq!(decision.payload_digest, intent.payload_digest);
            assert_eq!(decision.action_id, intent.action_id);
            assert!(secrets.is_empty());

            let store = Arc::clone(&self.store);
            let action_id = intent.action_id;
            let committed =
                tokio::task::spawn_blocking(move || store.inspect_broker_action(action_id))
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
            assert_eq!(committed.state, ActionState::Dispatching);
            assert_eq!(committed.dispatch_id, Some(dispatch_id));
            assert_eq!(committed.fence, intent.lineage_fence);

            let error = apply_adoption_ref_cas(repo, ref_name, &self.old_oid, &self.new_oid)
                .await
                .expect_err("le CAS Git sur l'ancien OID doit refuser");
            assert_eq!(error.code, ErrorCode::RevisionConflict);
            assert_eq!(error.reason_code, Some(ReasonCode::TargetMoved));
            Err(ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: ReasonCode::TargetMoved.as_str().to_owned(),
            })
        })
    }
}

// T-F010-006 / REQ-GIT-006. Un CAS périmé conserve la ref et son motif de refus.
#[test]
fn t_f010_006_records_git_target_moved_without_overwriting_it() {
    let dir = local_test_dir("f010-git-target-moved").unwrap();
    let fixture;
    let (lease, receipt) = {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let git = runtime
            .block_on(GitFixture::initialize("workspace"))
            .unwrap();
        fixture = runtime.block_on(open_git_journal_fixture_with_repo(
            dir.path(),
            0xf010_0026,
            Some(git.path().to_path_buf()),
        ));
        runtime.block_on(dispatch_against_moved_git_ref(&fixture, &git))
    };
    let reopened = Arc::try_unwrap(fixture.store)
        .unwrap()
        .restart_same_lineage()
        .unwrap();
    let phase = assert_reopened_ref_dispatch(&reopened, None, &lease, &receipt);
    assert_eq!(
        phase
            .pointer("/phase/reason")
            .and_then(serde_json::Value::as_str),
        Some("TARGET_MOVED")
    );
}

async fn dispatch_against_moved_git_ref(
    fixture: &GitJournalFixture,
    git: &GitFixture,
) -> (ResourceLeaseRecord, ActionReceipt) {
    let old_oid = git.oid("HEAD").await.unwrap();
    let new_oid = git
        .commit_after(&old_oid, "adoption proposal")
        .await
        .unwrap();
    let moved_oid = git
        .commit_after(&old_oid, "external advancement")
        .await
        .unwrap();
    assert_ne!(new_oid, moved_oid);
    git.git(&["update-ref", "--no-deref", GIT_TARGET, &old_oid.hex])
        .await
        .unwrap();
    assert_eq!(git.oid(GIT_TARGET).await.unwrap(), old_oid);
    assert_eq!(
        git.git(&["symbolic-ref", "HEAD"]).await.unwrap(),
        "refs/heads/workspace"
    );

    let executor = GitTargetMovedExecutor {
        store: Arc::clone(&fixture.store),
        repo: tokio::fs::canonicalize(git.path()).await.unwrap(),
        old_oid,
        new_oid,
    };
    let mut intent = fixture.intent.clone();
    intent.payload_digest = executor.payload_digest();
    let lease = acquire_git_fixture_lease(&fixture.store, &intent, None, 60_000).await;
    let fence = git_lease_fence(&lease);
    intent.lineage_fence = fence;
    let broker = fixture.broker(
        fence,
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(SqliteBrokerJournal::for_store_test(Arc::clone(
            &fixture.store,
        ))),
    );
    let AuthorizationOutcome::Authorized(decision) = broker
        .authorize_action(intent, &fixture.authority)
        .await
        .unwrap()
    else {
        panic!("autorisation de la fixture Git attendue");
    };

    git.git(&[
        "update-ref",
        "--no-deref",
        GIT_TARGET,
        &moved_oid.hex,
        &executor.old_oid.hex,
    ])
    .await
    .unwrap();
    assert_eq!(git.oid(GIT_TARGET).await.unwrap(), moved_oid);
    let checkout = git.checkout_bytes().await.unwrap();

    let result = broker
        .execute_authorized(
            decision.action_id,
            &decision.decision_ref,
            fence,
            &fixture.authority,
            &executor,
            &SecretResolutionSpy::in_memory(),
        )
        .await;

    assert_eq!(git.oid(GIT_TARGET).await.unwrap(), moved_oid);
    assert_eq!(git.oid("HEAD").await.unwrap(), executor.old_oid);
    assert_eq!(git.checkout_bytes().await.unwrap(), checkout);
    assert!(
        matches!(
            &result,
            Err(ActionBrokerError::ContractViolation {
                reason,
                terminal_immutable: false,
            }) if reason == "TARGET_MOVED"
        ),
        "le refus durable TARGET_MOVED est attendu : {result:?}"
    );
    let dispatch_id = broker
        .audit_events()
        .into_iter()
        .find_map(|event| match event {
            BrokerAuditEvent::ActionDispatchCommitted {
                action_id,
                dispatch_id,
                decision_ref,
            } if action_id == decision.action_id && decision_ref == decision.decision_ref => {
                Some(dispatch_id)
            }
            _ => None,
        })
        .expect("dispatch engagé pour la décision de publication");
    let expected = ActionReceipt {
        evaluation_id: decision.evaluation_id,
        action_id: decision.action_id,
        dispatch_id,
        decision_ref: decision.decision_ref,
        state: ActionState::ObservedFailure,
        output_digest: None,
        enforcement_refs: Vec::new(),
        remote_audit_ref: None,
        remote_audit_unavailable: false,
        observed_at_ms: TimestampMs::new(fixture.clock.utc_ms()),
    };
    (lease, expected)
}

#[tokio::test]
async fn t_f010_009_persists_git_observation_unknown_after_reopen() {
    const CHECKOUT_CHANGED: &str = "F010_FIXTURE_CHECKOUT_CHANGED";
    let dir = local_test_dir("f010-unknown").unwrap();
    let fixture = open_git_journal_fixture(dir.path(), 0xf010_0009).await;
    let executor = Arc::new(BrokerExecutionSpy::new());
    executor.set_next_execution_failure(SimulatedExecutionFailure::OutcomeUnknown {
        reason: CHECKOUT_CHANGED.into(),
    });
    let fence = fixture.intent.lineage_fence;
    let broker = fixture.broker(
        fence,
        executor.clone(),
        Arc::new(SqliteBrokerJournal::for_store_test(Arc::clone(
            &fixture.store,
        ))),
    );
    let GitJournalFixture {
        store,
        authority,
        intent,
        ..
    } = fixture;
    let action_id = intent.action_id;
    let AuthorizationOutcome::Authorized(decision) =
        broker.authorize_action(intent, &authority).await.unwrap()
    else {
        panic!("autorisation de la fixture Git attendue")
    };
    let result = broker
        .execute_authorized(
            action_id,
            &decision.decision_ref,
            fence,
            &authority,
            executor.as_ref(),
            &SecretResolutionSpy::in_memory(),
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ActionBrokerError::OutcomeUnknown { action_id: id, .. }) if id == action_id
        ),
        "issue inconnue attendue pour le dispatch Git de la fixture"
    );
    assert_eq!(executor.dispatch_count(), 1);
    let dispatch_id = executor.dispatches().first().unwrap().dispatch_id;
    drop(broker);
    assert_git_unknown_after_reopen(store, action_id, dispatch_id, CHECKOUT_CHANGED).await;
}

async fn assert_git_unknown_after_reopen(
    store: Arc<UnleashStore>,
    action_id: ActionId,
    dispatch_id: DispatchId,
    executor_reason: &str,
) {
    let (state, dispatches, events, observation, effects) =
        tokio::task::spawn_blocking(move || {
            let reopened = Arc::try_unwrap(store)
                .unwrap()
                .restart_same_lineage()
                .unwrap();
            reopened
                .reconcile_recovered_actions_after_restart()
                .unwrap();
            reopened.read_snapshot(|conn, _| {
                let key = action_id.to_string();
                let state: String = conn.query_row(
                    "SELECT state FROM actions WHERE action_id=?1",
                    [&key],
                    |row| row.get(0),
                )?;
                let dispatches: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM action_dispatches WHERE action_id=?1",
                    [&key],
                    |row| row.get(0),
                )?;
                let mut event_query = conn.prepare(
                "SELECT event_type FROM events WHERE aggregate_type='action' AND aggregate_id=?1
                 AND event_type IN ('ActionAuthorizationRequested','ActionAuthorized',
                                    'ActionDispatchCommitted','ActionObserved') ORDER BY sequence",
            )?;
                let events = event_query
                    .query_map([&key], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                let observation: Option<String> = conn
                    .query_row(
                        "SELECT phase_json FROM broker_phase_records
                     WHERE action_id=?1 AND phase_key='observation:1'",
                        [&key],
                        |row| row.get(0),
                    )
                    .optional()?;
                let effects: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM events WHERE event_type='IntegrationEffectObserved'",
                    [],
                    |row| row.get(0),
                )?;
                Ok((state, dispatches, events, observation, effects))
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state, "outcome_unknown");
    assert_eq!(dispatches, 1);
    assert_eq!(effects, 0);
    // La réouverture doit restituer l'observation de l'exécuteur et son reçu de dispatch.
    let observation =
        observation.expect("l'observation inconnue Git doit survivre à la réouverture");
    assert_eq!(
        events,
        [
            "ActionAuthorizationRequested",
            "ActionAuthorized",
            "ActionDispatchCommitted",
            "ActionObserved",
        ]
    );
    assert!(!observation.contains(executor_reason));
    let phase: serde_json::Value = serde_json::from_str(&observation).unwrap();
    let receipt = &phase["phase"]["receipt"];
    assert_eq!(receipt["dispatch_id"], dispatch_id.to_string());
    assert_eq!(receipt["state"], "outcome_unknown");
    assert!(receipt["output_digest"].is_null());
}

async fn run_case(loss: Loss) {
    let dir = local_test_dir("m1-broker-ledger").unwrap();
    let clock = Arc::new(ManualClock::default());
    let ids = Arc::new(DeterministicIdGenerator::new(0xfeed));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    config.id_generator = ids.clone();
    let open = config.clone();
    let store = Arc::new(
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(open).unwrap();
            store
                .register_principal("p-sys", "system", "p-sys")
                .unwrap();
            store
                .register_principal("p-other", "system", "p-other")
                .unwrap();
            store
        })
        .await
        .unwrap(),
    );
    let row = {
        let store = Arc::clone(&store);
        tokio::task::spawn_blocking(move || store.daemon_state())
            .await
            .unwrap()
            .unwrap()
    };
    let fence = LineageFence::new(row.authority_generation, row.daemon_epoch, Fence::new(0));
    // Une vraie commande de maintenance engagée fournit la cause control_plane durable.
    let cause_receipt = {
        let store = Arc::clone(&store);
        let ids = Arc::clone(&ids);
        let authority_generation = row.authority_generation;
        tokio::task::spawn_blocking(move || {
            commit_settings_cause(
                &store,
                authority_generation,
                RequestId::from_uuid(ids.new_uuid()),
                ids.new_command_id(),
            )
        })
        .await
        .unwrap()
    };
    let authority = compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "test-mandate".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::NetworkEgress])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from(["http.post".into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: None,
            allowed_network_hosts: Some(BTreeSet::from(["localhost".into()])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let journal = Arc::new(SqliteBrokerJournal::for_store_test(Arc::clone(&store)));
    let fault = Arc::new(FaultJournal {
        inner: Arc::clone(&journal),
        loss,
        fired: AtomicBool::new(false),
        dispatch: Mutex::new(None),
    });
    let obligation = Arc::new(BrokerExecutionSpy::new());
    let broker = ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        obligation,
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(fence),
        fault.clone(),
    );
    let intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_control_plane(
            ActorId::new("p-sys").unwrap(),
            format!("receipt:{cause_receipt}"),
        )
        .unwrap(),
        project_id: None,
        verb: "http.post".into(),
        resource_refs: vec![NormalizedResourceRef::NetworkEndpoint {
            host: "localhost".into(),
            port: Some(8000),
            is_private_or_loopback: true,
        }],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"body":"test"}))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::NetworkEgress,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: fence,
        action_deadline: TimestampMs::new(clock.utc_ms() + 60_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    let id = intent.action_id;
    let mut restart_intent = intent.clone();
    let mut no_cause = intent.clone();
    no_cause.action_id = ids.new_action_id();
    let rejected_action = no_cause.action_id;
    no_cause.subject = ActionSubject::new_control_plane(
        ActorId::new("p-sys").unwrap(),
        format!("receipt:{}", uuid::Uuid::from_u128(0xbad)),
    )
    .unwrap();
    assert!(broker.authorize_action(no_cause, &authority).await.is_err());
    let count = {
        let store = Arc::clone(&store);
        tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                conn.query_row(
                    "SELECT COUNT(*) FROM actions WHERE action_id=?1",
                    [rejected_action.to_string()],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(StoreError::from_rusqlite)
            })
        })
        .await
        .unwrap()
        .unwrap()
    };
    assert_eq!(count, 0);
    // Un reçu réel ne peut pas devenir une cause pour un autre principal.
    let mut wrong_actor = intent.clone();
    wrong_actor.action_id = ids.new_action_id();
    let wrong_actor_action = wrong_actor.action_id;
    wrong_actor.subject = ActionSubject::new_control_plane(
        ActorId::new("p-other").unwrap(),
        format!("receipt:{cause_receipt}"),
    )
    .unwrap();
    assert!(
        broker
            .authorize_action(wrong_actor, &authority)
            .await
            .is_err()
    );
    let count = {
        let store = Arc::clone(&store);
        tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                conn.query_row(
                    "SELECT COUNT(*) FROM actions WHERE action_id=?1",
                    [wrong_actor_action.to_string()],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(StoreError::from_rusqlite)
            })
        })
        .await
        .unwrap()
        .unwrap()
    };
    assert_eq!(count, 0);
    let AuthorizationOutcome::Authorized(decision) =
        broker.authorize_action(intent, &authority).await.unwrap()
    else {
        panic!("autorisation attendue")
    };
    let effects = Arc::new(AtomicUsize::new(0));
    let executor = LedgerCheckingExecutor {
        store: Arc::clone(&store),
        effects: Arc::clone(&effects),
    };
    let secrets = SecretResolutionSpy::in_memory();
    let outcome = broker
        .execute_authorized(
            id,
            &decision.decision_ref,
            fence,
            &authority,
            &executor,
            &secrets,
        )
        .await;
    if loss == Loss::None {
        assert!(outcome.is_ok());
    } else {
        assert!(matches!(
            outcome,
            Err(ActionBrokerError::OutcomeUnknown { .. })
        ));
    }
    let expected_effects = usize::from(matches!(loss, Loss::None | Loss::AfterObservation));
    assert_eq!(effects.load(Ordering::SeqCst), expected_effects);
    let dispatch = fault.dispatch.lock().unwrap().clone().unwrap();
    let BrokerJournalEntry::Dispatch { dispatch_id, .. } = &dispatch else {
        panic!("dispatch attendu")
    };
    let (before_restart, observed_events, dispatches, dispatch_events, observed_payload) = {
        let store = Arc::clone(&store);
        tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                let state = conn.query_row(
                    "SELECT state FROM actions WHERE action_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, String>(0),
                )
                .map_err(StoreError::from_rusqlite)?;
                let observed: i64 = conn.query_row("SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='ActionObserved'", [id.to_string()], |r| r.get(0)).map_err(StoreError::from_rusqlite)?;
                let dispatches: i64 = conn.query_row("SELECT COUNT(*) FROM action_dispatches WHERE action_id=?1", [id.to_string()], |r| r.get(0)).map_err(StoreError::from_rusqlite)?;
                let dispatch_events: i64 = conn.query_row("SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='ActionDispatchCommitted'", [id.to_string()], |r| r.get(0)).map_err(StoreError::from_rusqlite)?;
                let payload: Option<String> = conn.query_row("SELECT payload_json FROM events WHERE aggregate_id=?1 AND event_type='ActionObserved'", [id.to_string()], |r| r.get(0)).optional().map_err(StoreError::from_rusqlite)?;
                Ok((state, observed, dispatches, dispatch_events, payload))
            })
        })
        .await
        .unwrap()
        .unwrap()
    };
    assert_eq!(usize::try_from(observed_events).unwrap(), expected_effects);
    assert_eq!(dispatches, i64::from(loss != Loss::BeforeDispatch));
    assert_eq!(dispatch_events, dispatches);
    if expected_effects == 1 {
        let payload: serde_json::Value =
            serde_json::from_str(observed_payload.as_deref().unwrap()).unwrap();
        assert_eq!(payload["action_id"], id.to_string());
        assert_eq!(payload["evaluation_id"], decision.evaluation_id.to_string());
        assert_eq!(payload["dispatch_id"], dispatch_id.to_string());
        assert_eq!(payload["observation_revision"], 1);
        assert_eq!(
            payload["output_digest"],
            Sha256Digest::from_bytes(b"benign-local-result").to_string()
        );
    }
    match loss {
        Loss::None | Loss::AfterObservation => assert_eq!(before_restart, "observed_success"),
        Loss::AfterDispatch => assert_eq!(before_restart, "dispatching"),
        Loss::BeforeDispatch => assert_eq!(before_restart, "authorized"),
    }
    if loss != Loss::BeforeDispatch {
        // Même dans la même époque, un marqueur déjà engagé ne peut accorder un nouveau lancement.
        assert!(journal.append(&dispatch).await.is_err());
    }
    drop(broker);
    drop(fault);
    drop(journal);
    drop(executor);
    drop(secrets);
    let reopened = Arc::new(
        tokio::task::spawn_blocking(move || {
            let owned = Arc::try_unwrap(store).unwrap();
            let reopened = owned.restart_same_lineage().unwrap();
            reopened
                .reconcile_recovered_actions_after_restart()
                .unwrap();
            reopened
        })
        .await
        .unwrap(),
    );
    let reopened_row = {
        let reopened = Arc::clone(&reopened);
        tokio::task::spawn_blocking(move || reopened.daemon_state())
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(reopened_row.authority_generation, row.authority_generation);
    assert_eq!(
        reopened_row.daemon_epoch.as_u64(),
        row.daemon_epoch.as_u64() + 1
    );
    let after_restart = {
        let reopened = Arc::clone(&reopened);
        tokio::task::spawn_blocking(move || {
            reopened.read_snapshot(|conn, _| {
                conn.query_row(
                    "SELECT state FROM actions WHERE action_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, String>(0),
                )
                .map_err(StoreError::from_rusqlite)
            })
        })
        .await
        .unwrap()
        .unwrap()
    };
    if loss == Loss::AfterDispatch {
        assert_eq!(after_restart, "outcome_unknown");
    }
    if matches!(loss, Loss::None | Loss::AfterObservation) {
        assert_eq!(after_restart, "observed_success");
    }
    let journal2 = Arc::new(SqliteBrokerJournal::for_store_test(Arc::clone(&reopened)));
    if loss != Loss::BeforeDispatch {
        assert!(journal2.append(&dispatch).await.is_err());
    }
    let restart_fence = LineageFence::new(
        reopened_row.authority_generation,
        reopened_row.daemon_epoch,
        Fence::new(0),
    );
    restart_intent.lineage_fence = restart_fence;
    let fresh_broker = ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(restart_fence),
        journal2.clone(),
    );
    assert!(
        fresh_broker
            .authorize_action(restart_intent, &authority)
            .await
            .is_err()
    );
    // Le fence de la nouvelle époque modifie le manifeste. Ce refus ne prouve
    // donc pas à lui seul la réhydratation d'une évaluation identique ; on
    // vérifie aussi qu'aucune nouvelle intention n'a été engagée.
    let after_attempt = {
        let reopened = Arc::clone(&reopened);
        tokio::task::spawn_blocking(move || {
            reopened.read_snapshot(|conn, _| {
                let state: String = conn.query_row(
                    "SELECT state FROM actions WHERE action_id=?1",
                    [id.to_string()],
                    |r| r.get(0),
                ).map_err(StoreError::from_rusqlite)?;
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='ActionAuthorizationRequested'",
                    [id.to_string()],
                    |r| r.get(0),
                ).map_err(StoreError::from_rusqlite)?;
                Ok((state, count))
            })
        }).await.unwrap().unwrap()
    };
    assert_eq!(after_attempt, (after_restart, 1));
    assert_eq!(effects.load(Ordering::SeqCst), expected_effects);
    drop(fresh_broker);
    drop(journal2);
    tokio::task::spawn_blocking(move || drop(reopened))
        .await
        .unwrap();
}

struct SqliteGovernanceCacheJournal {
    sqlite: Arc<SqliteBrokerJournal>,
    mem: unleash_action_broker::InMemoryBrokerJournal,
}

impl SqliteGovernanceCacheJournal {
    fn new(sqlite: Arc<SqliteBrokerJournal>) -> Self {
        Self {
            sqlite,
            mem: unleash_action_broker::InMemoryBrokerJournal::new(),
        }
    }
}

impl BrokerJournalPort for SqliteGovernanceCacheJournal {
    fn revocation_epoch(&self) -> BoxFuture<'_, Result<u64, BrokerJournalError>> {
        self.sqlite.revocation_epoch()
    }

    fn read_governance_state<'a>(
        &'a self,
        subject_keys: &'a [String],
        project_id: Option<unleash_domain::ProjectId>,
    ) -> BoxFuture<'a, Result<unleash_action_broker::SharedGovernanceSnapshot, BrokerJournalError>>
    {
        self.sqlite.read_governance_state(subject_keys, project_id)
    }

    fn record_subject_governance<'a>(
        &'a self,
        actor_id: &'a str,
        subject_key: &'a str,
        project_id: Option<unleash_domain::ProjectId>,
        status: unleash_action_broker::SharedSubjectGovernanceStatus,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        self.sqlite
            .record_subject_governance(actor_id, subject_key, project_id, status)
    }

    fn bump_governance_epoch_sync(&self) {
        self.sqlite.bump_governance_epoch_sync();
    }

    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        self.mem.append(entry)
    }
}

#[test]
fn t_lot2_sqlite_multi_broker_cache_invalidates_across_store_and_revocation() {
    let dir = local_test_dir("lot2-sqlite-inter-broker").unwrap();
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(0xfeed_0022));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    config.id_generator = ids.clone();
    let store = Arc::new(UnleashStore::open(config).unwrap());
    store
        .register_principal("p-sys", "system", "p-sys")
        .unwrap();
    store
        .register_principal("p-other", "system", "p-other")
        .unwrap();
    store
        .register_principal("p-third", "system", "p-third")
        .unwrap();
    store
        .register_principal("p-clean", "system", "p-clean")
        .unwrap();
    store
        .register_principal("p-admin", "system", "p-admin")
        .unwrap();
    let row = store.daemon_state().unwrap();
    let fence = LineageFence::new(row.authority_generation, row.daemon_epoch, Fence::new(0));
    let commit_cause_for = |actor_name: &str, expected_rev: Revision| -> ReceiptId {
        let actor = ActorId::new(actor_name).unwrap();
        let payload = json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {"confirm_retention_shortening": false}
        });
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_uuid(ids.new_uuid()),
                    command_id: ids.new_command_id(),
                    authority_generation: row.authority_generation,
                    actor_ref: None,
                    project_id: None,
                    aggregate_id: row.authority_generation.as_uuid(),
                    expected_revision: expected_rev,
                    command_type: "SetSettings".into(),
                    payload: payload.as_object().unwrap().clone(),
                },
                target_aggregate: AggregateKind::Settings,
                operation_id: None,
                receipt_state: ReceiptState::Accepted,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::SetSettings {
                    scope_kind: SettingsScopeKind::User,
                    scope_id: "default".into(),
                    caller: CallerAuthority {
                        actor_id: actor,
                        role: CallerRole::PolicyAdmin,
                    },
                    patch: SettingsPatch::default(),
                },
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap()
            .receipt()
            .receipt_id
    };
    let cause_sys = commit_cause_for("p-sys", Revision::INITIAL);
    let cause_other = commit_cause_for("p-other", Revision::new(1));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let authority = compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(2),
        &[AuthorityLayer {
            layer_name: "test-mandate".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::NetworkEgress])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from(["http.post".into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: None,
            allowed_network_hosts: Some(BTreeSet::from(["localhost".into()])),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );

    let sqlite_a = Arc::new(SqliteBrokerJournal::for_store_test(Arc::clone(&store)));
    let sqlite_b = Arc::new(SqliteBrokerJournal::for_store_test(Arc::clone(&store)));
    let cached_journal_b = Arc::new(SqliteGovernanceCacheJournal::new(Arc::clone(&sqlite_b)));

    let mut cfg_zero = BrokerConfig::for_test(fence);
    cfg_zero.cache_ttl = Duration::ZERO;
    let mut cfg_cached = BrokerConfig::for_test(fence);
    cfg_cached.cache_ttl = Duration::from_secs(60);

    let broker_a = ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        cfg_zero.clone(),
        sqlite_a.clone(),
    );
    let broker_b_direct = ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        cfg_zero,
        sqlite_b.clone(),
    );
    let broker_b_cached = ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        cfg_cached,
        cached_journal_b,
    );

    let admin = CallerIdentity::admin(ActorId::new("p-admin").unwrap());
    let guard_a = Arc::new(DeterministicGuardDouble::allowing_unconditional(
        clock.clone(),
    ));
    let guard_b_direct = Arc::new(DeterministicGuardDouble::allowing_unconditional(
        clock.clone(),
    ));
    let guard_b_cached = Arc::new(DeterministicGuardDouble::allowing_unconditional(
        clock.clone(),
    ));

    runtime.block_on(async {
        for (broker, guard) in [
            (&broker_a, &guard_a),
            (&broker_b_direct, &guard_b_direct),
            (&broker_b_cached, &guard_b_cached),
        ] {
            broker
                .configure_guard(
                    &admin,
                    ConfigureGuardCommand {
                        endpoint: Some(String::from("https://guard.internal:8443")),
                        guard_mode: Some(GuardMode::GuardRequired),
                        cache_ttl_secs: Some(60),
                        ..ConfigureGuardCommand::default()
                    },
                    Some(guard.clone()),
                )
                .await
                .unwrap();
        }
    });

    let make_cp_intent =
        |actor: &str, receipt: ReceiptId, tag: &str, policy_rev: Revision| ActionIntent {
            action_id: ids.new_action_id(),
            subject: ActionSubject::new_control_plane(
                ActorId::new(actor).unwrap(),
                format!("receipt:{receipt}"),
            )
            .unwrap(),
            project_id: None,
            verb: "http.post".into(),
            resource_refs: vec![NormalizedResourceRef::NetworkEndpoint {
                host: "localhost".into(),
                port: Some(8000),
                is_private_or_loopback: true,
            }],
            payload_digest: ActionIntent::compute_payload_digest(&json!({"tag": tag})).unwrap(),
            reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
            effects_class: EffectsClass::NetworkEgress,
            scope_revision: Revision::new(2),
            policy_revision: policy_rev,
            lineage_fence: fence,
            action_deadline: TimestampMs::new(clock.utc_ms() + 60_000),
            isolation_requirements: IsolationRequirements::from_authority(&authority),
            secret_refs: Vec::new(),
            provenance: ActionProvenance::EngineInternal,
        };

    // 1. Broker B (cache 60 s adossé au port SQLite) met `Allow` en cache pour `p-sys`, `p-third` et `p-clean`.
    //    Broker B direct (purement `SqliteBrokerJournal`) autorise `p-other` avant révocation.
    runtime.block_on(async {
        let sys_1 = make_cp_intent("p-sys", cause_sys, "cache-sys", Revision::INITIAL);
        assert!(matches!(
            broker_b_cached.authorize_action(sys_1, &authority).await.unwrap(),
            AuthorizationOutcome::Authorized(ref d) if !d.from_cache
        ));
        let sys_2 = make_cp_intent("p-sys", cause_sys, "cache-sys", Revision::INITIAL);
        assert!(matches!(
            broker_b_cached.authorize_action(sys_2, &authority).await.unwrap(),
            AuthorizationOutcome::Authorized(ref d) if d.from_cache
        ));
        assert_eq!(guard_b_cached.evaluate_call_count(), 1);

        let third_1 = make_cp_intent("p-third", cause_sys, "cache-third", Revision::INITIAL);
        assert!(matches!(
            broker_b_cached.authorize_action(third_1, &authority).await.unwrap(),
            AuthorizationOutcome::Authorized(ref d) if !d.from_cache
        ));
        let clean_1 = make_cp_intent("p-clean", cause_sys, "cache-clean", Revision::INITIAL);
        assert!(matches!(
            broker_b_cached.authorize_action(clean_1, &authority).await.unwrap(),
            AuthorizationOutcome::Authorized(ref d) if !d.from_cache
        ));
        assert_eq!(guard_b_cached.evaluate_call_count(), 3);

        let other_1 = make_cp_intent("p-other", cause_other, "direct-other-1", Revision::INITIAL);
        assert!(matches!(
            broker_b_direct.authorize_action(other_1, &authority).await.unwrap(),
            AuthorizationOutcome::Authorized(ref d) if !d.from_cache
        ));
        assert_eq!(guard_b_direct.evaluate_call_count(), 1);
    });

    // 2. Révocation via UnleashStore (`CommandMutation::RevokeSubject` pour Actor `p-sys`) :
    //    Broker B invalide immédiatement son cache `Allow` sans attendre expiration -> `SUBJECT_REVOKED`.
    let epoch_before_store_revoke = runtime.block_on(sqlite_b.revocation_epoch()).unwrap();
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("p-admin").unwrap(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: row.authority_generation,
                actor_ref: None,
                project_id: None,
                aggregate_id: ids.new_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "RevokeSubject".into(),
                payload: json!({
                    "subject_kind": "actor",
                    "subject_id": "p-sys",
                    "scope_kind": "global",
                    "reason": "store revocation invalidates broker B"
                })
                .as_object()
                .unwrap()
                .clone(),
            },
            target_aggregate: AggregateKind::SubjectSuspension,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::RevokeSubject {
                subject_kind: unleash_store::SubjectKind::Actor,
                subject_id: String::from("p-sys"),
                scope_kind: String::from("global"),
                scope_id: String::from("global"),
                reason: String::from("store revocation invalidates broker B"),
                caller: CallerAuthority {
                    actor_id: ActorId::new("p-admin").unwrap(),
                    role: CallerRole::PolicyAdmin,
                },
                guard_propagated: false,
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();

    runtime.block_on(async {
        let epoch_after_store_revoke = sqlite_b.revocation_epoch().await.unwrap();
        assert!(
            epoch_after_store_revoke > epoch_before_store_revoke,
            "SQLite revocation_epoch doit progresser immédiatement après RevokeSubject"
        );

        let sys_3 = make_cp_intent("p-sys", cause_sys, "cache-sys", Revision::INITIAL);
        let sys_err = broker_b_cached
            .authorize_action(sys_3, &authority)
            .await
            .unwrap_err();
        assert_eq!(
            sys_err.to_ipc_error(None).reason_code,
            Some(ReasonCode::SubjectRevoked)
        );
        assert_eq!(guard_b_cached.evaluate_call_count(), 3);

        // L'epoch SQLite ayant changé, l'entrée de `p-third` est aussi évincée -> réévaluation forcée!
        let third_2 = make_cp_intent("p-third", cause_sys, "cache-third", Revision::INITIAL);
        assert!(matches!(
            broker_b_cached.authorize_action(third_2, &authority).await.unwrap(),
            AuthorizationOutcome::Authorized(ref d) if !d.from_cache
        ));
        assert_eq!(guard_b_cached.evaluate_call_count(), 4);
    });

    // 3. Révocation sur Broker A (purement `SqliteBrokerJournal`) propagée via SQLite :
    //    - `broker_b_cached` avait `p-clean` en cache -> immédiatement rejeté en `SUBJECT_REVOKED` sans appel garde!
    //    - `broker_b_direct` (purement `SqliteBrokerJournal`) rejette `p-other` en `SUBJECT_REVOKED` sans nouvel appel garde!
    runtime.block_on(async {
        let epoch_before_broker_a = sqlite_b.revocation_epoch().await.unwrap();
        broker_a
            .revoke_subject(
                &admin,
                RevokeSubjectCommand {
                    subject: TypedSubjectRef::Principal(ActorId::new("p-clean").unwrap()),
                    project_id: None,
                    expected_revision: Revision::INITIAL,
                    reason: String::from("broker A revoke invalidates broker B cached Allow"),
                },
            )
            .await
            .unwrap();
        broker_a
            .revoke_subject(
                &admin,
                RevokeSubjectCommand {
                    subject: TypedSubjectRef::Principal(ActorId::new("p-other").unwrap()),
                    project_id: None,
                    expected_revision: Revision::INITIAL,
                    reason: String::from("broker A revoke propagates to broker B direct"),
                },
            )
            .await
            .unwrap();
        assert!(sqlite_b.revocation_epoch().await.unwrap() > epoch_before_broker_a);

        let clean_2 = make_cp_intent("p-clean", cause_sys, "cache-clean", Revision::INITIAL);
        let clean_err = broker_b_cached
            .authorize_action(clean_2, &authority)
            .await
            .unwrap_err();
        assert_eq!(
            clean_err.to_ipc_error(None).reason_code,
            Some(ReasonCode::SubjectRevoked)
        );
        assert_eq!(guard_b_cached.evaluate_call_count(), 4);

        let other_err = broker_b_direct
            .authorize_action(
                make_cp_intent("p-other", cause_other, "direct-other-2", Revision::INITIAL),
                &authority,
            )
            .await
            .unwrap_err();
        assert_eq!(
            other_err.to_ipc_error(None).reason_code,
            Some(ReasonCode::SubjectRevoked)
        );
        assert_eq!(guard_b_direct.evaluate_call_count(), 1);
    });

    // 4. Révocation irréversible via SQLite et progression d'époque sur SetPolicy.
    assert!(
        store
            .record_broker_subject_governance(
                "p-admin",
                "principal:p-clean",
                None,
                unleash_store::SubjectStatus::Active,
                "cannot un-revoke",
            )
            .is_err()
    );
    let epoch_before_policy = runtime.block_on(sqlite_b.revocation_epoch()).unwrap();
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("p-admin").unwrap(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: row.authority_generation,
                actor_ref: None,
                project_id: None,
                aggregate_id: ids.new_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "SetPolicy".into(),
                payload: json!({
                    "scope_kind": "global",
                    "scope_id": "global",
                    "isolation_mode": "standard",
                    "policy_version": "lot2-v2",
                    "reason": "policy update bumps epoch"
                })
                .as_object()
                .unwrap()
                .clone(),
            },
            target_aggregate: AggregateKind::SecurityPolicy,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetPolicy {
                scope_kind: PolicyScopeKind::Global,
                scope_id: String::from("global"),
                isolation_mode: PolicyIsolationMode::Standard,
                policy_version: String::from("lot2-v2"),
                reason: String::from("policy update bumps epoch"),
                caller: CallerAuthority {
                    actor_id: ActorId::new("p-admin").unwrap(),
                    role: CallerRole::PolicyAdmin,
                },
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    assert!(runtime.block_on(sqlite_b.revocation_epoch()).unwrap() > epoch_before_policy);

    drop(broker_a);
    drop(broker_b_direct);
    drop(broker_b_cached);
    drop(sqlite_a);
    drop(sqlite_b);
    drop(runtime);
    drop(store);
}
