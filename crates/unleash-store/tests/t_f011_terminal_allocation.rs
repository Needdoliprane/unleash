// SPDX-License-Identifier: Apache-2.0
//! Oracles partiels F011 dans `SQLite` ; aucun host ni processus n'est lancé.
#![expect(
    clippy::unwrap_used,
    reason = "Fixtures synthétiques locales et assertions de contrat"
)]
use serde_json::json;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, Ordering},
};
use unleash_domain::{
    ActionOrigin, ActorId, AuthorityGeneration, AuthorizationEvaluationId, DispatchId, Fence,
    LineageFence, MissionId, PoolId, ProcessRunUuid, ProjectId, RequestId, Revision, Sha256Digest,
    TerminalId,
};
use unleash_protocol::{
    CommandEnvelope, ProtocolVersion, ReceiptState, canonical_sha256, canonicalize_to_vec,
};
use unleash_store::*;
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};

const PROJECT: ProjectId = ProjectId::from_u128(11);
const MISSION: MissionId = MissionId::from_u128(12);

fn fixture(
    observer: Arc<dyn CutpointObserver>,
) -> (
    Arc<UnleashStore>,
    StoreConfig,
    Arc<ManualClock>,
    TerminalAllocationPreparation,
    impl std::fmt::Debug,
) {
    let dir = local_test_dir("f011-store-synthetic").unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let clock = Arc::new(ManualClock::new(0));
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    cfg.id_generator = Arc::new(DeterministicIdGenerator::new(0xF011_030C));
    cfg.cutpoints = observer;
    let store = Arc::new(UnleashStore::open(cfg.clone()).unwrap());
    store
        .register_principal("human-alice", "user", "uid:fixture-alice")
        .unwrap();
    store
        .register_principal("human-bob", "user", "uid:fixture-bob")
        .unwrap();
    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let root_string = root.canonicalize().unwrap().to_str().unwrap().to_owned();
    let saved = root_string.clone();
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
  tx.execute("INSERT INTO projects(project_id,name,state,revision,created_at_ms,primary_root_path) VALUES(?1,'synthetic terminal fixture','active',2,?2,?3)",rusqlite::params![PROJECT.to_string(),now.as_i64(),saved])?;
  tx.execute("INSERT INTO missions(mission_id,project_id,owner_kind,owner_user_id,completion_policy,state,revision) VALUES(?1,?2,'user','human-alice','human','active',1)",rusqlite::params![MISSION.to_string(),PROJECT.to_string()])?;
  Ok(())
 }).unwrap();
    let runtime = configure_fixture_runtime(&store);
    let profile = runtime.profiles.first().unwrap();
    let prep = TerminalAllocationPreparation {
        mission_id: MISSION,
        mission_revision: Revision::new(1),
        scope: TerminalAllocationScope::ProjectConfiguration {
            project_id: PROJECT,
            revision: Revision::new(2),
        },
        purpose_key: "fixture-terminal".to_owned(),
        process_spec: NormalizedTerminalProcessSpec {
            program: "/usr/bin/true".to_owned(),
            arguments: vec!["literal; not a shell".to_owned()],
            requested_cwd: ".".to_owned(),
            cwd_canonical: root_string,
            environment: TerminalEnvironmentRef {
                profile_id: profile.profile_id.clone(),
                version: profile.version,
                digest: profile.digest().unwrap(),
            },
            rows: 24,
            cols: 80,
            readiness_timeout_ms: 10_000,
        },
        auxiliary: runtime.pools(),
        lease_ttl_ms: runtime.lease_ttl_ms,
    };
    (store, cfg, clock, prep, dir)
}

fn configure_fixture_runtime(
    store: &UnleashStore,
) -> terminal_allocations::TerminalRuntimeSettings {
    let runtime:terminal_allocations::TerminalRuntimeSettings=serde_json::from_value(json!({"schema_version":1,"profiles":[{"profile_id":"store-terminal-fixture","version":1,"variables":{"LANG":"C"}}],"max_hosts":2,"max_processes":2,"max_ptys":2,"lease_ttl_ms":60000})).unwrap();
    let command = unleash_domain::CommandId::from_u128(0xf011_fe01);
    let prepared = runtime
        .profiles
        .iter()
        .map(|p| store.prepare_terminal_environment(p, command).unwrap())
        .collect::<Vec<_>>();
    let patch = SettingsPatch {
        extra_typed: Some(
            json!({"terminal_runtime":runtime,"__terminal_prepared":prepared})
                .as_object()
                .unwrap()
                .clone(),
        ),
        ..SettingsPatch::default()
    };
    let actor = ActorId::new("uid:fixture-alice").unwrap();
    let authority = store.active_authority_generation().unwrap();
    store.commit_command(CommitCommandRequest {actor_id:actor.clone(),envelope:CommandEnvelope {protocol_version:ProtocolVersion,request_id:RequestId::from_u128(0xf011_fe02),command_id:command,authority_generation:authority,actor_ref:None,project_id:None,aggregate_id:authority.as_uuid(),expected_revision:Revision::INITIAL,command_type:"SetSettings".into(),payload:json!({"scope_kind":"user","scope_id":"default","patch":{"terminal_runtime":runtime}}).as_object().unwrap().clone()},target_aggregate:AggregateKind::Settings,operation_id:None,receipt_state:ReceiptState::Accepted,result_ref:None,retention_days_override:None,fence_assertion:None,mutation:CommandMutation::SetSettings {scope_kind:SettingsScopeKind::User,scope_id:"default".into(),caller:CallerAuthority {actor_id:actor,role:CallerRole::PolicyAdmin},patch},events:vec![],capacity_reservations:vec![],budget_reservations:vec![]}).unwrap();
    runtime
}
fn request(
    store: &UnleashStore,
    prep: TerminalAllocationPreparation,
    n: u128,
) -> CommitCommandRequest {
    let actor = ActorId::new("uid:fixture-alice").unwrap();
    let terminal = TerminalId::from_u128(n);
    CommitCommandRequest {
        actor_id: actor.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(n + 2000),
            command_id: unleash_domain::CommandId::from_u128(n + 1000),
            authority_generation: store.active_authority_generation().unwrap(),
            actor_ref: Some(actor.to_string()),
            project_id: Some(PROJECT),
            aggregate_id: terminal.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".to_owned(),
            payload: prep.command_payload().as_object().unwrap().clone(),
        },
        target_aggregate: AggregateKind::TerminalAllocation,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::PrepareTerminalAllocation {
            terminal_id: terminal,
            caller: CallerAuthority {
                actor_id: actor,
                role: CallerRole::HumanOperator,
            },
            preparation: prep,
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    }
}
fn read(store: &UnleashStore, id: u128) -> TerminalAllocationRecord {
    store
        .inspect_terminal_allocation_snapshot(TerminalId::from_u128(id))
        .unwrap()
        .value
        .unwrap()
}
fn counts(store: &UnleashStore) -> (i64, i64, i64, i64, i64, i64, i64) {
    store
        .read_snapshot(|c, _| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM terminal_allocations", [], |r| {
                    r.get(0)
                })?,
                c.query_row("SELECT COUNT(*) FROM actions", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM processes", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM terminal_sessions", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM resource_leases", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM capacity_reservations", [], |r| {
                    r.get(0)
                })?,
                // Configuration is an accepted fixture prerequisite. Count
                // only terminal command receipts for these allocation oracles.
                c.query_row(
                    "SELECT COUNT(*) FROM command_receipts WHERE command_type='AcquireTerminal'",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .unwrap()
}
fn authorizing(record: &TerminalAllocationRecord) -> BrokerPhaseRequest {
    let c = &record.context;
    let TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision,
    } = c.preparation.scope;
    let fence = LineageFence::new(c.authority_generation, c.daemon_epoch, Fence::new(0));
    let manifest=json!({"action_id":c.action_id,"subject":{"kind":"control_plane","principal_id":c.principal_id,"cause_ref":format!("receipt:{}",c.receipt_id),"invocation_id":null,"attempt_id":null,"replay_worker_id":null,"agent_id":null,"mission_id":null,"role_version":null},"project_id":project_id,"verb":TERMINAL_ALLOCATION_VERB,"resource_refs":record.resource_refs(),"payload_digest":record.payload_digest(),"reconcile_strategy":"observe_then_decide","effects_class":"process_exec","scope_revision":revision,"policy_revision":c.policy_revision,"lineage_fence":fence,"action_deadline":c.lease_expires_at,"isolation_requirements":{"mode":"standard","require_process_confinement":false,"required_capabilities":[]},"secret_refs":[],"provenance":{"origin":"engine_internal"}}).as_object().unwrap().clone();
    BrokerPhaseRequest {
        authority_generation: c.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation: BrokerEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_uuid(c.action_id.as_uuid()),
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorizing {
            intent: BrokerIntent {
                action_id: c.action_id,
                origin: ActionOrigin::ControlPlane {
                    control_principal_id: c.principal_id.clone(),
                },
                principal_id: c.principal_id.clone(),
                cause: BrokerCause::CommandReceipt {
                    receipt_id: c.receipt_id,
                },
                project_id: Some(project_id),
                payload_digest: record.payload_digest(),
                scope_revision: revision,
                policy_revision: c.policy_revision,
                lineage_fence: fence,
                action_deadline: c.lease_expires_at,
                reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
                intent_digest: canonical_sha256(&manifest).unwrap(),
                manifest,
            },
        },
    }
}
fn dispatch(store: &UnleashStore, record: &TerminalAllocationRecord) -> DispatchId {
    let first = authorizing(record);
    let committed = store.commit_broker_phase(first.clone()).unwrap();
    let BrokerPhase::Authorizing { intent } = first.phase.clone() else {
        unreachable!()
    };
    let decision = BrokerAuthorizationDecision {
        action_id: intent.action_id,
        evaluation_id: first.evaluation.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "synthetic-sqlite-allow".to_owned(),
        policy_revision: intent.policy_revision,
        scope_revision: intent.scope_revision,
        payload_digest: intent.payload_digest,
        expiry: Some(intent.action_deadline),
        applied_obligations: vec![],
        fallback_policy_ref: None,
        from_cache: false,
        executor: BrokerExecutor::Unleash,
    };
    let auth = store
        .commit_broker_phase(BrokerPhaseRequest {
            expected_revision: committed.revision,
            phase: BrokerPhase::Authorization {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                outcome: BrokerAuthorizationOutcome::Authorized {
                    decision: decision.clone(),
                },
                cause: BrokerAuthorizationCause::Evaluation,
            },
            ..first.clone()
        })
        .unwrap();
    let id = DispatchId::from_uuid(record.context.process_id.as_uuid());
    store
        .commit_broker_phase(BrokerPhaseRequest {
            expected_revision: auth.revision,
            phase: BrokerPhase::Dispatch {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                decision,
                dispatch_id: id,
                fence: intent.lineage_fence,
            },
            ..first
        })
        .unwrap();
    id
}
fn resolution(
    record: &TerminalAllocationRecord,
    dispatch_id: DispatchId,
) -> ResolveTerminalLaunchRequest {
    let c = &record.context;
    ResolveTerminalLaunchRequest {
        terminal_id: c.terminal_id,
        process_run_uuid: c.process_run_uuid,
        action_id: c.action_id,
        dispatch_id,
        authority_generation: c.authority_generation,
        expected_revision: record.revision,
        context_digest: record.context_digest,
        payload_digest: record.payload_digest(),
        caller: CallerAuthority {
            actor_id: c.actor_id.clone(),
            role: CallerRole::HumanOperator,
        },
        lease: FenceAssertion {
            lease_id: c.lease_id,
            authority_generation: c.authority_generation,
            daemon_epoch: c.daemon_epoch,
            fence: c.resource_fence,
            owner_id: c.principal_id.to_string(),
        },
    }
}
#[test]
fn t_f011_001_prepare_receipt_replay_and_exclusive_human_owner() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    let req = request(&s, p.clone(), 101);
    let receipt = s.commit_command(req.clone()).unwrap();
    assert_eq!(receipt.receipt().state, ReceiptState::Accepted);
    let record = read(&s, 101);
    assert_eq!(record.context.receipt_id, receipt.receipt().receipt_id);
    assert_eq!(record.context.actor_id.as_str(), "uid:fixture-alice");
    assert_eq!(record.context.principal_id.as_str(), "human-alice");
    assert_eq!(record.context.preparation, p);
    assert_eq!(counts(&s), (1, 0, 0, 0, 1, 3, 1));
    assert_eq!(
        s.execution_pool_state(PoolId::from_u128(1))
            .unwrap()
            .current_occupation,
        0
    );
    assert_eq!(
        s.commit_command(req.clone()).unwrap().receipt(),
        receipt.receipt()
    );
    assert_eq!(read(&s, 101), record);
    let mut divergent = req;
    if let CommandMutation::PrepareTerminalAllocation { preparation, .. } = &mut divergent.mutation
    {
        preparation.process_spec.environment.version = 2;
    }
    assert!(matches!(
        s.commit_command(divergent),
        Err(StoreError::IdempotencyConflict { .. })
    ));
    assert!(s.commit_command(request(&s, p.clone(), 102)).is_err());
    let mut bob = request(&s, p, 103);
    let actor = ActorId::new("uid:fixture-bob").unwrap();
    bob.actor_id = actor.clone();
    bob.envelope.actor_ref = Some(actor.to_string());
    if let CommandMutation::PrepareTerminalAllocation { caller, .. } = &mut bob.mutation {
        caller.actor_id = actor;
    }
    assert!(s.commit_command(bob).is_err());
    assert_eq!(counts(&s), (1, 0, 0, 0, 1, 3, 1));
}

#[test]
fn t_f011_001_missing_runtime_configuration_cannot_prepare_new_terminal() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    // Models historical storage without the new settings, retaining published
    // objects. A published object alone must never become an environment grant.
    s.execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
        tx.execute(
            "DELETE FROM settings WHERE scope_kind='user' AND scope_id='default'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let before = counts(&s);
    let result = s.commit_command(request(&s, p, 1601));
    assert!(
        matches!(&result,Err(StoreError::InvalidArgument {message,..}) if message=="terminal runtime is not configured"),
        "unexpected result: {result:?}"
    );
    assert_eq!(
        counts(&s),
        before,
        "no receipt, intention, lease, hold, process or PTY without configuration"
    );
}

#[test]
fn t_f011_003_missing_runtime_preserves_known_receipt_and_phase_but_never_grants_launch() {
    for committed_dispatch in [false, true] {
        let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
        let req = request(&s, p, 1701);
        let receipt = s.commit_command(req.clone()).unwrap();
        let record = read(&s, 1701);
        let marker = committed_dispatch.then(|| dispatch(&s, &record));
        s.execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
            tx.execute(
                "DELETE FROM settings WHERE scope_kind='user' AND scope_id='default'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let before = counts(&s);
        assert_eq!(
            s.commit_command(req).unwrap().receipt(),
            receipt.receipt(),
            "historical wire replay does not revalidate new settings"
        );
        if let Some(marker) = marker {
            assert!(
                s.commit_broker_phase(authorizing(&record))
                    .unwrap()
                    .replayed,
                "exact acquired phase remains historical"
            );
            let refused = s.resolve_terminal_launch(resolution(&record, marker));
            assert!(
                matches!(refused,Err(StoreError::InvalidArgument {message,..}) if message=="terminal runtime is not configured")
            );
            assert_eq!(
                read(&s, 1701).state,
                TerminalAllocationState::Allocated,
                "no launch permit consumed"
            );
        } else {
            let refused = s.commit_broker_phase(authorizing(&record));
            assert!(
                matches!(refused,Err(StoreError::InvalidArgument {message,..}) if message=="terminal runtime is not configured")
            );
        }
        assert_eq!(counts(&s), before);
        assert_eq!((counts(&s).2, counts(&s).3), (0, 0));
    }
}
struct FailAt {
    armed: AtomicBool,
    point: StoreCutpoint,
}
impl CutpointObserver for FailAt {
    fn hit(&self, p: StoreCutpoint) -> Result<(), StoreError> {
        if p == self.point && self.armed.swap(false, Ordering::AcqRel) {
            return Err(StoreError::CutpointInjected {
                cutpoint: format!("{p:?}"),
                message: "synthetic terminal allocation cut".to_owned(),
            });
        }
        Ok(())
    }
}
#[test]
fn t_f011_001_c1_preparation_rollback_has_no_receipt_lease_or_auxiliary_remainder() {
    let f = Arc::new(FailAt {
        armed: AtomicBool::new(false),
        point: StoreCutpoint::C1BeforeCommandCommit,
    });
    let (s, _cfg, _clock, p, _dir) = fixture(f.clone());
    let req = request(&s, p, 201);
    f.armed.store(true, Ordering::Release);
    assert!(matches!(
        s.commit_command(req.clone()),
        Err(StoreError::CutpointInjected { .. })
    ));
    assert_eq!(counts(&s), (0, 0, 0, 0, 0, 0, 0));
    let fences: i64 = s
        .read_snapshot(|c, _| {
            Ok(c.query_row("SELECT COUNT(*) FROM resource_fences", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(fences, 0);
    s.commit_command(req).unwrap();
    assert_eq!(counts(&s), (1, 0, 0, 0, 1, 3, 1));
}
#[test]
fn t_f011_001_two_attempts_same_purpose_have_one_durable_owner() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    let barrier = Arc::new(Barrier::new(2));
    let mut jobs = vec![];
    for n in [301, 302] {
        let s = s.clone();
        let gate = barrier.clone();
        let request = request(&s, p.clone(), n);
        jobs.push(std::thread::spawn(move || {
            gate.wait();
            s.commit_command(request)
        }));
    }
    let results = jobs
        .into_iter()
        .map(|j| j.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(counts(&s), (1, 0, 0, 0, 1, 3, 1));
}
#[test]
fn t_f011_004_auxiliary_saturation_is_separate_from_execution_and_atomic() {
    let (s, _cfg, _clock, mut p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p.clone(), 401)).unwrap();
    p.purpose_key = "second".to_owned();
    s.commit_command(request(&s, p.clone(), 402)).unwrap();
    p.purpose_key = "third".to_owned();
    assert!(matches!(
        s.commit_command(request(&s, p, 403)),
        Err(StoreError::CapacityBlocked(_))
    ));
    assert_eq!(counts(&s), (2, 0, 0, 0, 2, 6, 2));
    assert_eq!(
        s.execution_pool_state(PoolId::from_u128(1))
            .unwrap()
            .current_occupation,
        0
    );
}
#[test]
fn t_f011_005_exact_dispatch_and_resource_fence_resolve_only_once_without_os_rows() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p, 501)).unwrap();
    let record = read(&s, 501);
    assert!(
        s.resolve_terminal_launch(resolution(&record, DispatchId::from_u128(1)))
            .is_err()
    );
    let id = dispatch(&s, &record);
    assert_eq!(
        s.inspect_broker_action(record.context.action_id)
            .unwrap()
            .unwrap()
            .fence
            .fence,
        Fence::new(0)
    );
    assert_eq!(record.context.resource_fence, Fence::new(1));
    let good = resolution(&record, id);
    let mut wrong = good.clone();
    wrong.lease.fence = Fence::new(2);
    assert!(matches!(
        s.resolve_terminal_launch(wrong),
        Err(StoreError::StaleFence { .. })
    ));
    let mut wrong = good.clone();
    wrong.process_run_uuid = ProcessRunUuid::from_u128(999);
    assert!(s.resolve_terminal_launch(wrong).is_err());
    let mut wrong = good.clone();
    wrong.context_digest = Sha256Digest::from_bytes(b"not context");
    assert!(s.resolve_terminal_launch(wrong).is_err());
    let mut wrong = good.clone();
    wrong.dispatch_id = DispatchId::from_u128(999);
    assert!(s.resolve_terminal_launch(wrong).is_err());
    let resolved = s.resolve_terminal_launch(good.clone()).unwrap();
    assert_eq!(
        resolved.allocation.state,
        TerminalAllocationState::LaunchResolved
    );
    assert_eq!(resolved.allocation.dispatch_id, Some(id));
    assert!(s.resolve_terminal_launch(good).is_err());
    assert_eq!(counts(&s), (1, 1, 0, 0, 1, 3, 1));
}
#[test]
fn t_f011_003_expired_resource_context_cannot_resolve_or_release_its_holds() {
    let (s, _cfg, clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p, 601)).unwrap();
    let record = read(&s, 601);
    let id = dispatch(&s, &record);
    clock.advance_ms(60_000);
    assert!(matches!(
        s.resolve_terminal_launch(resolution(&record, id)),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(read(&s, 601).state, TerminalAllocationState::Allocated);
    assert_eq!(counts(&s), (1, 1, 0, 0, 1, 3, 1));
}
#[test]
fn t_f011_003_changed_project_or_mission_is_not_a_current_preparation() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p, 701)).unwrap();
    let record = read(&s, 701);
    s.execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
        tx.execute(
            "UPDATE projects SET revision=revision+1 WHERE project_id=?1",
            [PROJECT.to_string()],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(s.commit_broker_phase(authorizing(&record)).is_err());
    assert_eq!(counts(&s), (1, 0, 0, 0, 1, 3, 1));
}
#[test]
fn t_f011_005_resolution_cutpoints_preserve_rollback_and_never_reissue_a_lost_ack() {
    for point in [
        StoreCutpoint::C1BeforeCommandCommit,
        StoreCutpoint::C2AfterCommandCommit,
    ] {
        let f = Arc::new(FailAt {
            armed: AtomicBool::new(false),
            point,
        });
        let (s, _cfg, _clock, p, _dir) = fixture(f.clone());
        s.commit_command(request(&s, p, 801)).unwrap();
        let record = read(&s, 801);
        let id = dispatch(&s, &record);
        let req = resolution(&record, id);
        f.armed.store(true, Ordering::Release);
        assert!(matches!(
            s.resolve_terminal_launch(req.clone()),
            Err(StoreError::CutpointInjected { .. })
        ));
        if point == StoreCutpoint::C1BeforeCommandCommit {
            assert_eq!(read(&s, 801).state, TerminalAllocationState::Allocated);
            s.resolve_terminal_launch(req).unwrap();
        } else {
            assert_eq!(read(&s, 801).state, TerminalAllocationState::LaunchResolved);
            assert!(s.resolve_terminal_launch(req).is_err());
        }
        assert_eq!(counts(&s), (1, 1, 0, 0, 1, 3, 1));
    }
}
#[test]
fn t_f011_003_restart_and_other_authority_never_reactivate_preparation() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p, 901)).unwrap();
    let record = read(&s, 901);
    let mut stale = authorizing(&record);
    stale.authority_generation = AuthorityGeneration::from_u128(999);
    assert!(matches!(
        s.commit_broker_phase(stale),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));
    let owned = Arc::try_unwrap(s).unwrap();
    let s = owned.restart_same_lineage().unwrap();
    assert!(matches!(
        s.commit_broker_phase(authorizing(&record)),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(counts(&s), (1, 0, 0, 0, 1, 3, 1));
}

fn stored_terminal_history(store: &UnleashStore) -> Vec<Vec<Vec<rusqlite::types::Value>>> {
    store
        .read_snapshot(|conn, _| {
            ["processes", "terminal_sessions"]
                .into_iter()
                .map(|table| {
                    let mut query = conn.prepare(&format!("SELECT * FROM {table} ORDER BY 1"))?;
                    let n = query.column_count();
                    Ok(query
                        .query_map([], |r| {
                            (0..n).map(|i| r.get(i)).collect::<Result<Vec<_>, _>>()
                        })?
                        .collect::<Result<Vec<_>, _>>()?)
                })
                .collect()
        })
        .unwrap()
}

fn seed_historical_terminal(store: &UnleashStore, hash: Sha256Digest) -> TerminalId {
    let lease = store
        .acquire_lease(AcquireLeaseRequest {
            resource_kind: "terminal".to_owned(),
            resource_key: "synthetic-legacy-resource".to_owned(),
            owner_type: "principal".to_owned(),
            owner_id: "human-alice".to_owned(),
            ttl_ms: 60_000,
        })
        .unwrap();
    let d = store.daemon_state().unwrap();
    let old_terminal = TerminalId::from_u128(10001);
    // Stored historical fixture only; these rows do not attest an OS process.
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
        tx.execute("INSERT INTO actions(action_id,origin_kind,control_principal_id,action_type,payload_hash,policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms) VALUES('legacy-terminal-action','control_plane','human-alice','process_exec',?1,0,?2,?3,0,'outcome_unknown','observe_then_decide',1,?4)",rusqlite::params![hash.to_string(),d.authority_generation.to_string(),i64::try_from(d.daemon_epoch.as_u64()).unwrap(),now.as_i64()])?;
        tx.execute("INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,identity_backend,owner_uid,cwd_ref,state,last_observed_at_ms,exit_code) VALUES('legacy-process','legacy-terminal-action','legacy-run',?1,'macos_proc_pidinfo',1,'synthetic historical cwd','exited',0,0)",[d.authority_generation.to_string()])?;
        tx.execute("INSERT INTO terminal_sessions(terminal_id,process_id,owner_agent_id,mission_id,purpose_key,rows,cols,lease_id,input_seq,durable_log_seq,state) VALUES(?1,'legacy-process',NULL,?2,'legacy-purpose',24,80,?3,0,0,'exited')",rusqlite::params![old_terminal.to_string(),MISSION.to_string(),lease.lease_id.to_string()])?;Ok(())
    }).unwrap();
    old_terminal
}

fn assert_terminal_intent_catalogue(store: &UnleashStore, historical_terminal: TerminalId) {
    store
        .read_snapshot(|conn, _| {
            let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, CURRENT_SCHEMA_VERSION);
            let revision: i64 = conn.query_row(
                "SELECT control_revision FROM terminal_sessions WHERE terminal_id=?1",
                [historical_terminal.to_string()],
                |row| row.get(0),
            )?;
            assert_eq!(revision, 0);
            let has_intents: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM terminal_control_intents)
                     OR EXISTS(SELECT 1 FROM terminal_input_intents)
                     OR EXISTS(SELECT 1 FROM terminal_renewal_intents)
                     OR EXISTS(SELECT 1 FROM terminal_release_intents)",
                [],
                |row| row.get(0),
            )?;
            assert!(!has_intents);
            let mut objects = conn.prepare("SELECT 1 FROM sqlite_schema WHERE name=?1")?;
            for name in [
                "terminal_input_intents",
                "terminal_input_one_pending",
                "terminal_input_sequence_reserved",
                "terminal_input_initial",
                "terminal_input_immutable",
                "terminal_input_transition",
                "terminal_input_durable",
                "terminal_renewal_one_pending",
                "terminal_renewal_command",
                "terminal_renewal_initial",
                "terminal_renewal_immutable",
                "terminal_renewal_transition",
                "terminal_renewal_durable",
                "terminal_renewal_exclusive",
                "terminal_renewal_transfer_links",
                "terminal_renewal_transfer_link_initial",
                "terminal_renewal_transfer_link_immutable",
                "terminal_renewal_transfer_link_durable",
                "terminal_control_no_pending_renewal",
                "terminal_input_no_pending_renewal",
                "terminal_release_intents",
                "terminal_release_one_pending",
                "terminal_release_initial",
                "terminal_release_immutable",
                "terminal_release_transition",
                "terminal_release_durable",
                "terminal_release_exclusive",
                "terminal_input_no_pending_release",
                "terminal_control_no_pending_release",
                "terminal_renewal_no_pending_release",
            ] {
                assert!(objects.exists([name])?, "missing {name}");
            }
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .unwrap();
}

// T-F011-001, T-F011-003, T-F011-005 et T-F011-010 sur le schéma courant (REQ-PERSIST-005).
#[test]
fn t_f011_current_schema_reopens_terminal_history_allocations_and_receipts() {
    let (store, config, _clock, mut preparation, _directory) =
        fixture(Arc::new(NoopCutpointObserver));
    let terminal = seed_historical_terminal(&store, preparation.process_spec.environment.digest);
    let first = request(&store, preparation.clone(), 1201);
    preparation.purpose_key = "second-reopen-terminal".into();
    let second = request(&store, preparation, 1202);
    let actor = first.actor_id.clone();
    let commands = [first.envelope.command_id, second.envelope.command_id];
    store.commit_command(first).unwrap();
    store.commit_command(second).unwrap();
    let allocations = [1201, 1202].map(|id| read(&store, id));
    let receipts = commands.map(|id| store.inspect_command_receipt(&actor, id).unwrap());
    assert!(
        receipts
            .iter()
            .all(|receipt| matches!(receipt, ReceiptInspectionOutcome::Full(_)))
    );
    let history = stored_terminal_history(&store);
    Arc::try_unwrap(store).unwrap().shutdown().unwrap();

    let reopened = UnleashStore::open(config).unwrap();
    assert_eq!(
        reopened.daemon_state().unwrap().schema_version,
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(stored_terminal_history(&reopened), history);
    assert!(
        reopened
            .inspect_terminal_allocation_snapshot(terminal)
            .unwrap()
            .value
            .is_none()
    );
    assert_eq!([1201, 1202].map(|id| read(&reopened, id)), allocations);
    assert_eq!(
        commands.map(|id| reopened.inspect_command_receipt(&actor, id).unwrap()),
        receipts
    );
    assert_terminal_intent_catalogue(&reopened, terminal);
    reopened.shutdown().unwrap();
}

#[test]
fn t_f011_current_schema_reopens_prepared_renewal_and_replays_its_receipt() {
    let (store, config, clock, preparation, _directory) = fixture(Arc::new(NoopCutpointObserver));
    let allocation = control_scenarios::observe_fixture(&store, &clock, preparation);
    clock.set_utc_ms(112);
    let request = control_scenarios::registered_request(&store, &allocation, 1701);
    let accepted = store.commit_command(request.clone()).unwrap();
    let read_intent = |store: &UnleashStore| {
        store
            .inspect_terminal_renewal_request(&request.actor_id, request.envelope.command_id)
            .unwrap()
            .value
            .unwrap()
    };
    let intent = read_intent(&store);
    Arc::try_unwrap(store).unwrap().shutdown().unwrap();

    let reopened = UnleashStore::open(config.clone()).unwrap();
    assert_eq!(read_intent(&reopened), intent);
    assert_eq!(
        reopened.commit_command(request.clone()).unwrap(),
        CommitOutcome::IdempotentReplay(accepted.receipt().clone())
    );
    reopened
        .read_snapshot(|conn, _| {
            assert!(
                conn.prepare(
                    "SELECT 1 FROM terminal_renewal_intents
                     WHERE action_id=?1 AND refusal_event_id IS NULL",
                )?
                .exists([intent.context.action_id.to_string()])?
            );
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .unwrap();
    reopened.shutdown().unwrap();
    let after_replay = UnleashStore::open(config).unwrap();
    assert_eq!(read_intent(&after_replay), intent);
    after_replay.shutdown().unwrap();
}

#[test]
fn t_f011_003_real_restore_keeps_preparation_historical_without_reactivating_it() {
    let (s, cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p, 1101)).unwrap();
    let record = read(&s, 1101);
    let portable = cfg.data_root.join("portable-terminal");
    s.prepare_backup(PrepareBackupRequest {
        destination_dir: portable.clone(),
        retention_tier: BackupRetentionTier::Manual,
        coverage: "db_and_objects".to_owned(),
    })
    .unwrap();
    Arc::try_unwrap(s).unwrap().shutdown().unwrap();
    let target = local_test_dir("f011-terminal-restore").unwrap();
    let target_cfg = StoreConfig::new(target.path());
    UnleashStore::restore_backup(
        RestoreBackupRequest {
            backup_dir: portable,
            target_data_root: target.path().to_owned(),
            actor_id: "uid:fixture-alice".to_owned(),
            command_id: unleash_domain::CommandId::from_u128(1102),
            command_digest: Sha256Digest::from_bytes(
                b"synthetic restoration of terminal preparation",
            ),
            source_authority_generation: record.context.authority_generation,
            source_db_unreadable: false,
            source_db_path: Some(cfg.db_path),
            source_artifacts_dir: Some(cfg.artifacts_dir),
            neutralizer: Arc::new(EmptyExecutorNeutralizer),
        },
        target_cfg.clone(),
    )
    .unwrap();
    let restored = UnleashStore::open(target_cfg).unwrap();
    let current = restored.active_authority_generation().unwrap();
    assert_ne!(current, record.context.authority_generation);
    assert_eq!(read(&restored, 1101), record);
    let mut intent = authorizing(&record);
    intent.authority_generation = current;
    assert!(matches!(
        restored.commit_broker_phase(intent),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));
    let (allocations, actions, processes, terminals, leases, capacity, _) = counts(&restored);
    assert_eq!(
        (allocations, actions, processes, terminals, leases, capacity),
        (1, 0, 0, 0, 1, 3)
    );
    let acquired: i64 = restored
        .read_snapshot(|c, _| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM command_receipts WHERE command_type='AcquireTerminal'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(acquired, 1);
}

#[test]
fn t_f011_001_registered_unknown_resource_between_dispatch_and_resolution_blocks_launch() {
    let (s, _cfg, _clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p, 1201)).unwrap();
    let record = read(&s, 1201);
    let marker = dispatch(&s, &record);
    let c = record.context.clone();
    // Negative injection of a legacy registration with incomplete identity.
    // The backend label is historical fixture data, never an OS observation.
    s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
        tx.execute("INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,identity_backend,owner_uid,cwd_ref,state,last_observed_at_ms) VALUES('foreign-unknown-process',?1,'foreign-unknown-generation',?2,'macos_proc_pidinfo',1,'synthetic legacy cwd','unknown',?3)",rusqlite::params![c.action_id.to_string(),c.authority_generation.to_string(),now.as_i64()])?;
        tx.execute("INSERT INTO terminal_sessions(terminal_id,process_id,owner_agent_id,mission_id,purpose_key,rows,cols,lease_id,input_seq,durable_log_seq,state) VALUES('foreign-unknown-terminal','foreign-unknown-process',NULL,?1,?2,24,80,?3,0,0,'suspect')",rusqlite::params![c.preparation.mission_id.to_string(),c.preparation.purpose_key,c.lease_id.to_string()])?;Ok(())
    }).unwrap();
    assert!(
        s.resolve_terminal_launch(resolution(&record, marker))
            .is_err(),
        "a registered resource is not disproved by a separate preparation row"
    );
    assert_eq!(read(&s, 1201).state, TerminalAllocationState::Allocated);
}

#[test]
fn t_f011_001_future_disposition_requires_bound_observation_and_frees_only_active_property() {
    let (s, _cfg, clock, p, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, p.clone(), 1301)).unwrap();
    let old = read(&s, 1301);
    s.commit_broker_phase(authorizing(&old)).unwrap();
    s.register_principal(
        "synthetic-disposition-observer",
        "system",
        "system:synthetic-disposition-observer",
    )
    .unwrap();
    let digest = old.context_digest;
    let hash = old.context.preparation.process_spec.environment.digest;
    let action = old.context.action_id;
    s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
        for(id,kind,binding)in[("early","observation",format!("terminal-disposition:v1:{digest}")),("claim","claim",format!("terminal-disposition:v1:{digest}")),("other","observation","terminal-disposition:v1:other-context".to_owned())]{tx.execute("INSERT INTO evidence(evidence_id,kind,action_id,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability) VALUES(?1,?2,?3,?4,?5,'synthetic-disposition-observer',?6,1,'available')",rusqlite::params![id,kind,action.to_string(),binding,hash.to_string(),now.as_i64()])?;}Ok(())
    }).unwrap();
    clock.advance_ms(1);
    let marker = dispatch(&s, &old);
    // A pre-dispatch observation must not retire a later marker.
    for evidence in ["early", "claim", "other"] {
        assert!(s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{tx.execute("UPDATE terminal_allocations SET state='retired',revision=revision+1,retirement_evidence_id=?2,retired_at_ms=?3 WHERE terminal_id=?1",rusqlite::params![TerminalId::from_u128(1301).to_string(),evidence,now.as_i64()])?;Ok(())}).is_err());
    }
    s.resolve_terminal_launch(resolution(&old, marker)).unwrap();
    // Old evidence cannot be retroactively attached after the marker.
    assert!(s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,_|{tx.execute("INSERT INTO terminal_disposition_observations(evidence_id,terminal_id,context_digest,observation_object_hash,dispatch_id) VALUES('early',?1,?2,?3,?4)",rusqlite::params![TerminalId::from_u128(1301).to_string(),digest.to_string(),hash.to_string(),marker.to_string()])?;Ok(())}).is_err());
    assert!(s.commit_command(request(&s, p.clone(), 1302)).is_err());
    let proof_hash = publish_disposition_fixture(&s, &old, marker, clock.utc_ms());
    // A fresh evidence ID cannot wrap an observation dated before its marker.
    let terminal = old.context.terminal_id;
    assert!(s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,_|{
      tx.execute("INSERT INTO terminal_disposition_observations(evidence_id,terminal_id,context_digest,observation_object_hash,dispatch_id) VALUES('repacked',?1,?2,?3,?4)",rusqlite::params![terminal.to_string(),digest.to_string(),proof_hash.to_string(),marker.to_string()])?;
      tx.execute("INSERT INTO evidence(evidence_id,kind,action_id,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability) VALUES('repacked','observation',?1,?2,?3,'synthetic-disposition-observer',0,1,'available')",rusqlite::params![action.to_string(),format!("terminal-disposition:v1:{digest}"),proof_hash.to_string()])?;Ok(())
    }).is_err());
    let context = old.context.clone();
    // Models ONLY the future verified producer's atomic disposition transaction.
    // Metadata precedes its NEW evidence after the marker; no real OS proof here.
    s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
        tx.execute("INSERT INTO terminal_disposition_observations(evidence_id,terminal_id,context_digest,observation_object_hash,dispatch_id) VALUES('bound',?1,?2,?3,?4)",rusqlite::params![context.terminal_id.to_string(),digest.to_string(),proof_hash.to_string(),marker.to_string()])?;
        tx.execute("INSERT INTO evidence(evidence_id,kind,action_id,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability) VALUES('bound','observation',?1,?2,?3,'synthetic-disposition-observer',?4,1,'available')",rusqlite::params![context.action_id.to_string(),format!("terminal-disposition:v1:{digest}"),proof_hash.to_string(),now.as_i64()])?;
        tx.execute("UPDATE terminal_allocations SET state='retired',revision=revision+1,retirement_evidence_id='bound',retired_at_ms=?2 WHERE terminal_id=?1",rusqlite::params![context.terminal_id.to_string(),now.as_i64()])?;
        tx.execute("UPDATE resource_leases SET state='released' WHERE lease_id=?1",[context.lease_id.to_string()])?;
        for id in[context.host_reservation_id,context.child_reservation_id,context.pty_reservation_id]{tx.execute("UPDATE capacity_reservations SET state='released',released_at_ms=?2 WHERE reservation_id=?1",rusqlite::params![id.to_string(),now.as_i64()])?;}Ok(())
    }).unwrap();
    s.commit_command(request(&s, p, 1303)).unwrap();
    let next = read(&s, 1303);
    assert_eq!(next.context.resource_fence, Fence::new(2));
    assert_ne!(next.context.process_run_uuid, old.context.process_run_uuid);
    assert!(s.resolve_terminal_launch(resolution(&old, marker)).is_err());
    // A later unknown registration reusing the old terminal ID is not covered
    // by retirement of another process/run. No neutralization is fabricated.
    let c = old.context.clone();
    s.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
        tx.execute("INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,identity_backend,owner_uid,cwd_ref,state,last_observed_at_ms) VALUES('rebound-unknown-process',?1,'rebound-unknown-run',?2,'macos_proc_pidinfo',1,'synthetic legacy cwd','unknown',?3)",rusqlite::params![c.action_id.to_string(),c.authority_generation.to_string(),now.as_i64()])?;
        tx.execute("INSERT INTO terminal_sessions(terminal_id,process_id,owner_agent_id,mission_id,purpose_key,rows,cols,lease_id,input_seq,durable_log_seq,state) VALUES(?1,'rebound-unknown-process',NULL,?2,?3,24,80,?4,0,0,'suspect')",rusqlite::params![c.terminal_id.to_string(),c.preparation.mission_id.to_string(),c.preparation.purpose_key,c.lease_id.to_string()])?;Ok(())
    }).unwrap();
    assert!(s.commit_broker_phase(authorizing(&next)).is_err());
}

// Writer fixtures only: synthetic OS facts exercise atomic correlation, not OS qualification.
fn launch_observation_fixture(
    s: &UnleashStore,
    r: &TerminalAllocationRecord,
    dispatch_id: DispatchId,
    captured: i64,
    received: i64,
) -> (
    terminal_allocations::TerminalLaunchObservation,
    BrokerPhaseRequest,
) {
    launch_observation_state_fixture(s, r, dispatch_id, captured, received, true)
}

fn launch_observation_state_fixture(
    s: &UnleashStore,
    r: &TerminalAllocationRecord,
    dispatch_id: DispatchId,
    captured: i64,
    received: i64,
    exited: bool,
) -> (
    terminal_allocations::TerminalLaunchObservation,
    BrokerPhaseRequest,
) {
    launch_observation_with_input_state_fixture(
        s,
        r,
        dispatch_id,
        captured,
        received,
        exited,
        Some(
            terminal_allocations::terminal_acquisition_query::TerminalObservedInputState {
                last_confirmed_input_seq: 0,
                unknown_input_seqs: vec![],
            },
        ),
    )
}

fn launch_observation_with_input_state_fixture(
    s: &UnleashStore,
    r: &TerminalAllocationRecord,
    dispatch_id: DispatchId,
    captured: i64,
    received: i64,
    exited: bool,
    input_state: Option<
        terminal_allocations::terminal_acquisition_query::TerminalObservedInputState,
    >,
) -> (
    terminal_allocations::TerminalLaunchObservation,
    BrokerPhaseRequest,
) {
    let c = &r.context;
    let d = s.daemon_state().unwrap();
    let observation = terminal_allocations::TerminalLaunchObservation {
        terminal_id: c.terminal_id,
        action_id: c.action_id,
        dispatch_id,
        context_digest: r.context_digest,
        host_id: c.host_id,
        process_run_uuid: c.process_run_uuid,
        pid: 123,
        pgid: 123,
        owner_uid: d.owner_uid,
        boot_identity: d.boot_identity,
        start_identity: "synthetic-sqlite-start".into(),
        identity_backend: "macos_proc_pidinfo".into(),
        manifest_digest: Sha256Digest::from_bytes(b"synthetic manifest"),
        effective_environment_digest: c.preparation.process_spec.environment.digest,
        durable_log_seq: 0,
        input_state,
        observed_at_ms: unleash_domain::TimestampMs::new(captured),
        exit_code: exited.then_some(0),
        exit_signal: None,
        exited,
    };
    let hash = canonical_sha256(&observation).unwrap();
    let bytes = canonicalize_to_vec(&observation).unwrap();
    let pin = s
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".into(),
            owner_kind: "terminal_launch_observation".into(),
            owner_id: c.terminal_id.to_string(),
        })
        .unwrap();
    s.write_prepared_object_bytes(&pin, &bytes).unwrap();
    s.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: pin.pin_id,
        object_hash: hash,
        object_generation: pin.object_generation,
        owner_kind: "terminal_launch_observation".into(),
        owner_id: c.terminal_id.to_string(),
        source_field: dispatch_id.to_string(),
    })
    .unwrap();
    let original = authorizing(r);
    let intent_digest = match original.phase {
        BrokerPhase::Authorizing { intent } => intent.intent_digest,
        _ => unreachable!(),
    };
    let snapshot = s.inspect_broker_action(c.action_id).unwrap().unwrap();
    let phase = BrokerPhaseRequest {
        authority_generation: c.authority_generation,
        expected_revision: snapshot.revision,
        evaluation: original.evaluation,
        phase: BrokerPhase::Observation {
            action_id: c.action_id,
            intent_digest,
            receipt: BrokerActionReceipt {
                action_id: c.action_id,
                evaluation_id: original.evaluation.evaluation_id,
                dispatch_id,
                decision_ref: "synthetic-sqlite-allow".into(),
                state: unleash_domain::ActionState::ObservedSuccess,
                output_digest: Some(hash),
                enforcement_refs: vec![],
                remote_audit_ref: None,
                remote_audit_unavailable: false,
                observed_at_ms: unleash_domain::TimestampMs::new(received),
            },
            observation_revision: Revision::new(1),
            cause: BrokerObservationCause::Execution,
            reason: None,
        },
    };
    (observation, phase)
}

#[path = "support/terminal_control_scenarios.rs"]
mod control_scenarios;

#[test]
fn t_f011_003_capture_precedes_receipt_and_observation_commit_replays_without_new_rows() {
    for point in [
        StoreCutpoint::C1BeforeCommandCommit,
        StoreCutpoint::C2AfterCommandCommit,
    ] {
        let fault = Arc::new(FailAt {
            armed: AtomicBool::new(false),
            point,
        });
        let (s, _cfg, clock, prep, _dir) = fixture(fault.clone());
        s.commit_command(request(&s, prep, 1401)).unwrap();
        let before = read(&s, 1401);
        clock.set_utc_ms(100);
        let id = dispatch(&s, &before);
        s.resolve_terminal_launch(resolution(&before, id)).unwrap();
        let record = read(&s, 1401);
        clock.set_utc_ms(105);
        let (observation, phase) = launch_observation_fixture(&s, &record, id, 101, 103);
        fault.armed.store(true, Ordering::Release);
        let cut_result = s.commit_terminal_launch_observation(observation.clone(), phase.clone());
        assert!(
            matches!(&cut_result, Err(StoreError::CutpointInjected { .. })),
            "point={point:?}, result={cut_result:?}"
        );
        let committed_before_retry = point == StoreCutpoint::C2AfterCommandCommit;
        assert_eq!(
            (counts(&s).2, counts(&s).3),
            if committed_before_retry {
                (1, 1)
            } else {
                (0, 0)
            }
        );
        let committed = s
            .commit_terminal_launch_observation(observation.clone(), phase.clone())
            .unwrap();
        assert_eq!(committed.replayed, committed_before_retry);
        let replay = s
            .commit_terminal_launch_observation(observation, phase.clone())
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.event_cursor, committed.event_cursor);
        assert_eq!((counts(&s).2, counts(&s).3), (1, 1));
        let times=s.read_snapshot(|conn,_| {
            Ok(conn.query_row("SELECT p.last_observed_at_ms,d.ended_at_ms FROM processes p JOIN action_dispatches d ON d.action_id=p.action_id WHERE p.process_id=?1 AND d.dispatch_id=?2",rusqlite::params![record.context.process_id.to_string(),id.to_string()],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?)))?)
        }).unwrap();
        assert_eq!(
            times,
            (101, 103),
            "capture and later broker receipt are distinct durable facts"
        );
        let mut forged = phase;
        if let BrokerPhase::Observation { receipt, .. } = &mut forged.phase {
            receipt.enforcement_refs.push("unproven-control".into());
        }
        assert!(s.commit_broker_phase(forged).is_err());
        assert!(
            s.resolve_terminal_launch(resolution(&before, id)).is_err(),
            "observation replay never reissues launch permit"
        );
    }
}

#[test]
fn t_f011_003_capture_before_dispatch_or_after_receipt_cannot_publish_process_rows() {
    for captured in [99, 104] {
        let (s, _cfg, clock, prep, _dir) = fixture(Arc::new(NoopCutpointObserver));
        s.commit_command(request(&s, prep, 1501)).unwrap();
        let before = read(&s, 1501);
        clock.set_utc_ms(100);
        let id = dispatch(&s, &before);
        s.resolve_terminal_launch(resolution(&before, id)).unwrap();
        let record = read(&s, 1501);
        clock.set_utc_ms(105);
        let (observation, phase) = launch_observation_fixture(&s, &record, id, captured, 103);
        let prior = s
            .inspect_broker_action(record.context.action_id)
            .unwrap()
            .unwrap();
        let refused = s.commit_terminal_launch_observation(observation, phase);
        assert!(
            matches!(refused,Err(StoreError::InvalidArgument {message,..}) if message=="terminal capture timestamp is outside dispatch and receipt")
        );
        assert_eq!((counts(&s).2, counts(&s).3), (0, 0));
        assert_eq!(
            s.inspect_broker_action(record.context.action_id)
                .unwrap()
                .unwrap(),
            prior,
            "failed evidence cannot append a phase or advance action"
        );
        let (phases,events)=s.read_snapshot(|conn,_| {
            let action=record.context.action_id.to_string();
            Ok((conn.query_row("SELECT COUNT(*) FROM broker_phase_records WHERE action_id=?1 AND phase_key LIKE 'observation:%'",[&action],|row|row.get::<_,i64>(0))?,conn.query_row("SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='ActionObserved'",[&action],|row|row.get::<_,i64>(0))?))
        }).unwrap();
        assert_eq!((phases, events), (0, 0));
    }
}

// REQ-TERM-003 : un refus certain avant tout envoi à l'hôte est consigné comme un échec observé,
// sans preuve OS, et laisse l'allocation intacte ; un succès sans preuve reste refusé.
#[test]
fn t_f011_003_refused_launch_is_an_observed_failure_without_proof_or_allocation_change() {
    let (s, _cfg, clock, prep, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, prep, 1601)).unwrap();
    let before = read(&s, 1601);
    clock.set_utc_ms(100);
    let id = dispatch(&s, &before);
    let snapshot = s
        .inspect_broker_action(before.context.action_id)
        .unwrap()
        .unwrap();
    clock.set_utc_ms(105);
    let observation = |state, reason| unproven_launch_observation(&s, &before, id, state, reason);
    // Un succès sans preuve OS reste refusé : la garde des producteurs d'observation est conservée.
    assert!(
        matches!(
            s.commit_broker_phase(observation(
                unleash_domain::ActionState::ObservedSuccess,
                None
            )),
            Err(StoreError::InvalidArgument { message, .. })
                if message == "terminal OS observation producer not qualified"
        ),
        "un succès sans preuve OS n'est jamais admis"
    );
    assert_eq!(
        s.inspect_broker_action(before.context.action_id)
            .unwrap()
            .unwrap(),
        snapshot,
        "un refus de l'écrivain n'avance pas l'action"
    );
    // Refus certain avant tout envoi : admis sans preuve, l'allocation n'est pas modifiée.
    s.commit_broker_phase(observation(
        unleash_domain::ActionState::ObservedFailure,
        Some("Terminal launch refused before host dispatch".into()),
    ))
    .unwrap();
    let after = read(&s, 1601);
    assert_eq!(
        after.state,
        TerminalAllocationState::Allocated,
        "le lancement n'est pas résolu"
    );
    assert_eq!(
        after.revision, before.revision,
        "l'allocation n'est pas modifiée"
    );
    assert_eq!(
        after.dispatch_id, None,
        "le permis à usage unique est intact"
    );
    assert_eq!(
        after.action_state,
        Some(unleash_domain::ActionState::ObservedFailure),
        "le refus est certain, pas une issue à réconcilier"
    );
    assert_eq!((counts(&s).2, counts(&s).3), (0, 0));
    // Un refus certain n'est jamais suivi d'une exécution de la même action : le writer refuse
    // une nouvelle évaluation d'une action terminée, donc aucun second dispatch ne peut suivre.
    // Comme le journal du daemon, la demande porte la révision courante de l'action.
    let mut again = authorizing(&after);
    again.evaluation.evaluation_id = AuthorizationEvaluationId::from_u128(0x1601_0001);
    again.expected_revision = s
        .inspect_broker_action(after.context.action_id)
        .unwrap()
        .unwrap()
        .revision;
    assert!(
        matches!(
            s.commit_broker_phase(again),
            Err(StoreError::InvalidArgument { message, .. })
                if message == "chaîne de réévaluation broker invalide"
        ),
        "aucune nouvelle évaluation d'une action terminée n'est admise"
    );
    let settled = read(&s, 1601);
    assert!(settled.dispatch_id.is_none());
    assert_eq!(
        settled.action_state,
        Some(unleash_domain::ActionState::ObservedFailure)
    );
    assert_eq!((counts(&s).2, counts(&s).3), (0, 0));
}

/// Motif attendu quand un refus certain (`ObservedFailure`) est présenté sans preuve OS pour une
/// intention de terminal dont le permis à usage unique est déjà consommé (REQ-TERM-003).
const CONSUMED_PERMIT: &str = "terminal certain refusal requires an unconsumed permit";

/// Observation d'exécution sans preuve OS pour l'action d'une allocation ; l'écrivain tranche.
fn unproven_launch_observation(
    store: &UnleashStore,
    record: &TerminalAllocationRecord,
    dispatch: DispatchId,
    state: unleash_domain::ActionState,
    reason: Option<String>,
) -> BrokerPhaseRequest {
    let original = authorizing(record);
    let intent_digest = match original.phase {
        BrokerPhase::Authorizing { intent } => intent.intent_digest,
        _ => unreachable!(),
    };
    BrokerPhaseRequest {
        authority_generation: record.context.authority_generation,
        expected_revision: store
            .inspect_broker_action(record.context.action_id)
            .unwrap()
            .unwrap()
            .revision,
        evaluation: original.evaluation,
        phase: BrokerPhase::Observation {
            action_id: record.context.action_id,
            intent_digest,
            receipt: BrokerActionReceipt {
                action_id: record.context.action_id,
                evaluation_id: original.evaluation.evaluation_id,
                dispatch_id: dispatch,
                decision_ref: "synthetic-sqlite-allow".into(),
                state,
                output_digest: None,
                enforcement_refs: vec![],
                remote_audit_ref: None,
                remote_audit_unavailable: false,
                observed_at_ms: unleash_domain::TimestampMs::new(103),
            },
            observation_revision: Revision::new(1),
            cause: BrokerObservationCause::Execution,
            reason,
        },
    }
}

// REQ-TERM-003 : un refus certain n'est admis sans preuve OS que si le permis de lancement n'est
// pas consommé. Permis consommé, l'intention est mutée : rien n'est affirmé à sa place.
#[test]
fn t_f011_003_certain_launch_refusal_requires_an_unconsumed_permit() {
    let (s, _cfg, clock, prep, _dir) = fixture(Arc::new(NoopCutpointObserver));
    s.commit_command(request(&s, prep, 1602)).unwrap();
    let before = read(&s, 1602);
    clock.set_utc_ms(100);
    let id = dispatch(&s, &before);
    s.resolve_terminal_launch(resolution(&before, id)).unwrap();
    let resolved = read(&s, 1602);
    assert_eq!(
        resolved.state,
        TerminalAllocationState::LaunchResolved,
        "précondition : le permis est consommé"
    );
    let action = s
        .inspect_broker_action(before.context.action_id)
        .unwrap()
        .unwrap();
    clock.set_utc_ms(105);
    assert!(
        matches!(
            s.commit_broker_phase(unproven_launch_observation(
                &s,
                &resolved,
                id,
                unleash_domain::ActionState::ObservedFailure,
                None,
            )),
            Err(StoreError::InvalidArgument { message, .. }) if message == CONSUMED_PERMIT
        ),
        "un refus certain n'est jamais admis pour un permis consommé"
    );
    assert_eq!(read(&s, 1602), resolved, "l'allocation n'est pas modifiée");
    assert_eq!(
        s.inspect_broker_action(before.context.action_id)
            .unwrap()
            .unwrap(),
        action,
        "l'action reste en cours : l'issue n'est pas affirmée"
    );
    assert_eq!((counts(&s).2, counts(&s).3), (0, 0));
}

fn publish_disposition_fixture(
    store: &UnleashStore,
    record: &TerminalAllocationRecord,
    marker: DispatchId,
    observed_at: i64,
) -> Sha256Digest {
    let c = &record.context;
    let bytes=canonicalize_to_vec(&json!({"schema_version":1,"fixture":"sqlite_contract_only_not_os_observation","terminal_id":c.terminal_id,"process_run_uuid":c.process_run_uuid,"action_id":c.action_id,"dispatch_id":marker,"authority_generation":c.authority_generation,"daemon_epoch":c.daemon_epoch,"resource_fence":c.resource_fence,"context_digest":record.context_digest,"observed_at_ms":observed_at,"observation_kind":"generation_neutralized"})).unwrap();
    let hash = Sha256Digest::from_bytes(&bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "fixture".to_owned(),
            owner_id: "f011-synthetic-disposition".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, &bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "fixture".to_owned(),
            owner_id: "f011-synthetic-disposition".to_owned(),
            source_field: "typed_observation".to_owned(),
        })
        .unwrap();
    hash
}

#[path = "support/terminal_release_disposition_scenarios.rs"]
mod release_disposition_scenarios;

// REQ-TERM-010: one Store-only tracer for the sealed factual disposition.
// All process identities and the ACK below are synthetic fixture data. No host,
// native inspector, executable, socket or effect adapter is constructed here.
type DispositionRows = Vec<Vec<rusqlite::types::Value>>;

fn disposition_rows(store: &UnleashStore, sql: &str) -> DispositionRows {
    let sql = sql.to_owned();
    store
        .read_snapshot(move |conn, _| {
            let mut statement = conn.prepare(&sql)?;
            let width = statement.column_count();
            let records = statement
                .query_map([], |row| {
                    (0..width)
                        .map(|column| row.get::<_, rusqlite::types::Value>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(records)
        })
        .unwrap()
}

fn disposition_conserved_rows(store: &UnleashStore) -> Vec<(&'static str, DispositionRows)> {
    [
        (
            "allocation",
            "SELECT * FROM terminal_allocations ORDER BY terminal_id",
        ),
        ("process", "SELECT * FROM processes ORDER BY process_id"),
        (
            "terminal attachment and PTY facts",
            "SELECT terminal_id,process_id,owner_agent_id,mission_id,purpose_key,rows,cols,lease_id,input_seq,durable_log_seq,state FROM terminal_sessions ORDER BY terminal_id",
        ),
        (
            "lease identity, deadline and fence",
            "SELECT lease_id,authority_generation,resource_kind,resource_key,owner_type,owner_id,daemon_epoch,fence,boot_identity,expires_at_ms FROM resource_leases ORDER BY lease_id",
        ),
        (
            "physical reservations",
            "SELECT * FROM capacity_reservations ORDER BY reservation_id",
        ),
        (
            "monotone resource fences",
            "SELECT * FROM resource_fences ORDER BY resource_kind,resource_key",
        ),
        (
            "native action identities",
            "SELECT action_id,action_type FROM actions ORDER BY action_id",
        ),
        (
            "execution dispatch identities",
            "SELECT action_id,dispatch_id FROM action_dispatches ORDER BY action_id,dispatch_id",
        ),
        (
            "broker dispatch identities",
            "SELECT action_id,dispatch_id FROM broker_dispatches ORDER BY action_id,dispatch_id",
        ),
        (
            "consumed dispatch phases",
            "SELECT action_id,phase_key FROM broker_phase_records WHERE phase_key='dispatch' ORDER BY action_id",
        ),
    ]
    .into_iter()
    .map(|(label, sql)| (label, disposition_rows(store, sql)))
    .collect()
}

fn disposition_envelope(
    store: &UnleashStore,
    caller: &CallerAuthority,
    terminal: TerminalId,
    revision: Revision,
    command: unleash_domain::CommandId,
    command_type: &str,
    payload: serde_json::Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(command.as_uuid()),
        command_id: command,
        authority_generation: store.active_authority_generation().unwrap(),
        actor_ref: Some(caller.actor_id.to_string()),
        project_id: Some(PROJECT),
        aggregate_id: terminal.as_uuid(),
        expected_revision: revision,
        command_type: command_type.to_owned(),
        payload: match payload {
            serde_json::Value::Object(payload) => payload,
            _ => unreachable!("synthetic terminal command payload must be an object"),
        },
    }
}

fn disposition_release_record(
    store: &UnleashStore,
    caller: &CallerAuthority,
    command: unleash_domain::CommandId,
) -> terminal_allocations::terminal_release_types::TerminalReleaseRecord {
    store
        .inspect_terminal_release_request(&caller.actor_id, command)
        .unwrap()
        .value
        .unwrap()
}

fn disposition_release_authorizing(
    record: &terminal_allocations::terminal_release_types::TerminalReleaseRecord,
) -> BrokerPhaseRequest {
    let c = &record.context;
    let fence = LineageFence::new(c.authority_generation, c.daemon_epoch, Fence::new(0));
    let manifest = json!({
        "action_id": c.action_id,
        "subject": {
            "kind": "control_plane",
            "principal_id": c.principal_id,
            "cause_ref": format!("receipt:{}", c.receipt_id),
            "invocation_id": null,
            "attempt_id": null,
            "replay_worker_id": null,
            "agent_id": null,
            "mission_id": null,
            "role_version": null
        },
        "project_id": c.project_id,
        "verb": terminal_allocations::terminal_release_types::TERMINAL_RELEASE_VERB,
        "resource_refs": [{"kind": "terminal", "value": c.terminal_id}],
        "payload_digest": record.context_digest,
        "reconcile_strategy": "observe_then_decide",
        "effects_class": "process_exec",
        "scope_revision": c.scope_revision,
        "policy_revision": c.policy_revision,
        "lineage_fence": fence,
        "action_deadline": c.source_expires_at_ms,
        "isolation_requirements": {
            "mode": "standard",
            "require_process_confinement": false,
            "required_capabilities": []
        },
        "secret_refs": [],
        "provenance": {"origin": "engine_internal"}
    })
    .as_object()
    .unwrap()
    .clone();
    BrokerPhaseRequest {
        authority_generation: c.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation: BrokerEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_uuid(c.action_id.as_uuid()),
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorizing {
            intent: BrokerIntent {
                action_id: c.action_id,
                origin: ActionOrigin::ControlPlane {
                    control_principal_id: c.principal_id.clone(),
                },
                principal_id: c.principal_id.clone(),
                cause: BrokerCause::CommandReceipt {
                    receipt_id: c.receipt_id,
                },
                project_id: Some(c.project_id),
                payload_digest: record.context_digest,
                scope_revision: c.scope_revision,
                policy_revision: c.policy_revision,
                lineage_fence: fence,
                action_deadline: c.source_expires_at_ms,
                reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
                intent_digest: canonical_sha256(&manifest).unwrap(),
                manifest,
            },
        },
    }
}

fn disposition_release_dispatch(
    store: &UnleashStore,
    record: &terminal_allocations::terminal_release_types::TerminalReleaseRecord,
) -> (BrokerPhaseRequest, BrokerIntent, DispatchId) {
    let first = disposition_release_authorizing(record);
    let authorizing = store.commit_broker_phase(first.clone()).unwrap();
    let BrokerPhase::Authorizing { intent } = first.phase.clone() else {
        unreachable!()
    };
    let decision = BrokerAuthorizationDecision {
        action_id: intent.action_id,
        evaluation_id: first.evaluation.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "synthetic-sqlite-release-allow".to_owned(),
        policy_revision: intent.policy_revision,
        scope_revision: intent.scope_revision,
        payload_digest: intent.payload_digest,
        expiry: Some(intent.action_deadline),
        applied_obligations: vec![],
        fallback_policy_ref: None,
        from_cache: false,
        executor: BrokerExecutor::Unleash,
    };
    let authorized = store
        .commit_broker_phase(BrokerPhaseRequest {
            expected_revision: authorizing.revision,
            phase: BrokerPhase::Authorization {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                outcome: BrokerAuthorizationOutcome::Authorized {
                    decision: decision.clone(),
                },
                cause: BrokerAuthorizationCause::Evaluation,
            },
            ..first.clone()
        })
        .unwrap();
    let dispatch = DispatchId::from_u128(0xf011_d154);
    store
        .commit_broker_phase(BrokerPhaseRequest {
            expected_revision: authorized.revision,
            phase: BrokerPhase::Dispatch {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                decision,
                dispatch_id: dispatch,
                fence: intent.lineage_fence,
            },
            ..first.clone()
        })
        .unwrap();
    (first, intent, dispatch)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "After extracting builders, this one ordered witness keeps its sealed prefix and conservation/replay oracles together"
)]
fn t_f011_010_dispose_sealed_release_uses_exact_fact_without_native_dispatch() {
    use terminal_allocations::terminal_release_history::{
        TerminalReleaseHistoryTarget, qualify_terminal_release_history_source,
    };
    use terminal_allocations::terminal_release_types::{
        ResolveTerminalReleaseRequest, TerminalReleaseNativeAck, TerminalReleaseObservation,
        TerminalReleaseRequest, TerminalReleaseState,
    };
    use unleash_domain::{ActionState, CommandId, TimestampMs};

    let (store, _config, clock, preparation, _directory) = fixture(Arc::new(NoopCutpointObserver));
    let terminal_number = 0xf011_d001;
    store
        .commit_command(request(&store, preparation, terminal_number))
        .unwrap();
    let allocation = read(&store, terminal_number);
    clock.set_utc_ms(100);
    let launch_dispatch = dispatch(&store, &allocation);
    store
        .resolve_terminal_launch(resolution(&allocation, launch_dispatch))
        .unwrap();
    let resolved = read(&store, terminal_number);
    clock.set_utc_ms(105);
    let (launch, launch_phase) =
        launch_observation_state_fixture(&store, &resolved, launch_dispatch, 101, 103, false);
    store
        .commit_terminal_launch_observation(launch, launch_phase)
        .unwrap();

    let caller = CallerAuthority {
        actor_id: allocation.context.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let control_revision = store
        .read_snapshot(|conn, _| {
            let rev: i64 = conn.query_row(
                "SELECT control_revision FROM terminal_sessions",
                [],
                |row| row.get(0),
            )?;
            Ok(Revision::new(u64::try_from(rev).unwrap()))
        })
        .unwrap();
    let source_command = CommandId::from_u128(0xf011_d101);
    let release_request = TerminalReleaseRequest {
        terminal_id: allocation.context.terminal_id,
        process_run_uuid: allocation.context.process_run_uuid,
        lease_id: allocation.context.lease_id,
        fence: allocation.context.resource_fence,
    };
    clock.set_utc_ms(200);
    store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope: disposition_envelope(
                &store,
                &caller,
                release_request.terminal_id,
                control_revision,
                source_command,
                "ReleaseTerminal",
                serde_json::to_value(&release_request).unwrap(),
            ),
            target_aggregate: AggregateKind::TerminalControl,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PrepareTerminalRelease {
                caller: caller.clone(),
                request: release_request,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    let prepared = disposition_release_record(&store, &caller, source_command);
    let (first, intent, source_dispatch) = disposition_release_dispatch(&store, &prepared);
    // Consume only the durable Store permit. No native consumer is present.
    store
        .resolve_terminal_release(ResolveTerminalReleaseRequest {
            caller: caller.clone(),
            action_id: prepared.context.action_id,
            context_digest: prepared.context_digest,
            expected_revision: prepared.revision,
            dispatch_id: source_dispatch,
        })
        .unwrap();
    clock.set_utc_ms(205);
    let dispatched = store
        .inspect_broker_action(prepared.context.action_id)
        .unwrap()
        .unwrap();
    store
        .commit_broker_phase(BrokerPhaseRequest {
            authority_generation: prepared.context.authority_generation,
            expected_revision: dispatched.revision,
            evaluation: first.evaluation,
            phase: BrokerPhase::Observation {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                receipt: BrokerActionReceipt {
                    action_id: intent.action_id,
                    evaluation_id: AuthorizationEvaluationId::from_uuid(intent.action_id.as_uuid()),
                    dispatch_id: source_dispatch,
                    decision_ref: "synthetic-sqlite-release-allow".to_owned(),
                    state: ActionState::OutcomeUnknown,
                    output_digest: None,
                    enforcement_refs: vec![],
                    remote_audit_ref: None,
                    remote_audit_unavailable: false,
                    observed_at_ms: TimestampMs::new(clock.utc_ms()),
                },
                observation_revision: Revision::new(1),
                cause: BrokerObservationCause::Execution,
                reason: None,
            },
        })
        .unwrap();
    let unknown = disposition_release_record(&store, &caller, source_command);
    assert_eq!(unknown.state, TerminalReleaseState::OutcomeUnknown);
    assert_eq!(
        unknown.broker_action_state,
        Some(ActionState::OutcomeUnknown)
    );
    let c = &unknown.context;
    // This tracer has exactly one lease. Concurrent leases need their own case;
    // conserved_rows omits state only because the sole source lease is asserted
    // reconciling here and released after the disposition.
    assert_eq!(
        disposition_rows(
            &store,
            "SELECT lease_id,state FROM resource_leases ORDER BY lease_id"
        ),
        vec![vec![
            rusqlite::types::Value::Text(c.lease_id.to_string()),
            rusqlite::types::Value::Text("reconciling".to_owned()),
        ]]
    );
    let stable = disposition_conserved_rows(&store);
    let source_receipt = store
        .inspect_command_receipt(&caller.actor_id, source_command)
        .unwrap();
    let target = TerminalReleaseHistoryTarget {
        project_id: PROJECT,
        terminal_id: c.terminal_id,
        process_run_uuid: c.process_run_uuid,
        action_id: c.action_id,
        dispatch_id: source_dispatch,
    };
    let authority = caller.clone();
    let source = store
        .read_snapshot(move |conn, _| {
            qualify_terminal_release_history_source(conn, &authority, target)
        })
        .unwrap();
    clock.set_utc_ms(210);
    let observation = TerminalReleaseObservation {
        schema_version: 1,
        ack: TerminalReleaseNativeAck {
            key: source.key.clone(),
            host_id: c.host_id,
            process_id: c.process_id,
            terminal_id: c.terminal_id,
            os_identity: c.expected_os_identity.clone(),
            durable_log_seq: 0,
            last_confirmed_input_seq: 0,
            unknown_input_seqs: vec![],
        },
        manifest_digest: Sha256Digest::from_bytes(b"sqlite-only-release-inspection-not-os-proof"),
        captured_at_ms: TimestampMs::new(210),
    };
    let proof_hash = canonical_sha256(&observation).unwrap();
    let ack_hash = canonical_sha256(&observation.ack).unwrap();
    let bytes = canonicalize_to_vec(&observation).unwrap();
    let proof = store
        .prepare_object(PrepareObjectRequest {
            object_hash: proof_hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "action".to_owned(),
            owner_id: c.action_id.to_string(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&proof, &bytes).unwrap();
    let history_envelope = disposition_envelope(
        &store,
        &caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(0xf011_d102),
        "ReconcileProcess",
        json!({
            "kind": "attest_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": c.action_id,
            "source_dispatch_id": source_dispatch
        }),
    );
    let history_commit = store
        .commit_terminal_release_reconciliation(caller.clone(), history_envelope, Some(proof))
        .unwrap();
    let history_receipt = history_commit.receipt().clone();
    assert_eq!(history_receipt.state, ReceiptState::Completed);
    let history_ref = history_receipt.result_ref.as_deref().unwrap();
    let history = store
        .inspect_terminal_release_reconciliation_result(
            &caller,
            history_receipt.command_id,
            history_ref,
            PROJECT,
        )
        .unwrap()
        .value;
    assert_eq!(history.observation_object_hash, proof_hash);
    assert_eq!(history.native_ack_digest, ack_hash);
    assert_eq!(history.source_receipt_id, c.receipt_id);
    assert_eq!(history.source_action_id, c.action_id);
    assert_eq!(history.source_dispatch_id, source_dispatch);
    assert_eq!(history.source_context_digest, unknown.context_digest);
    assert_eq!(history.observed_at_ms, TimestampMs::new(210));
    assert_ne!(history.cursor, history_receipt.event_cursor);
    assert_eq!(disposition_conserved_rows(&store), stable);
    let attested = disposition_release_record(&store, &caller, source_command);
    assert_eq!(attested.state, unknown.state);
    assert_eq!(
        attested.broker_action_state,
        Some(ActionState::OutcomeUnknown)
    );

    let dispose_envelope = disposition_envelope(
        &store,
        &caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(0xf011_d103),
        "ReconcileProcess",
        json!({
            "kind": "dispose_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": history.source_action_id,
            "source_dispatch_id": history.source_dispatch_id,
            "source_receipt_id": history.source_receipt_id,
            "history_command_id": history_receipt.command_id,
            "history_receipt_id": history_receipt.receipt_id,
            "history_result_ref": history_ref,
            "observation_object_hash": history.observation_object_hash
        }),
    );
    let disposition = store
        .commit_terminal_release_reconciliation(caller.clone(), dispose_envelope.clone(), None)
        .expect("a sealed exact Release fact must permit its Store-only ledger disposition");
    let receipt = disposition.receipt();
    let expected_revision = Revision::new(c.control_revision.as_u64() + 1);
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.new_revision, expected_revision);
    let disposition_ref = format!(
        "terminal-release-disposition:{}:{source_dispatch}",
        c.action_id
    );
    assert_eq!(
        receipt.result_ref.as_deref(),
        Some(disposition_ref.as_str())
    );
    let disposed = disposition_release_record(&store, &caller, source_command);
    assert_eq!(disposed.state, TerminalReleaseState::Disposed);
    assert_eq!(disposed.context, unknown.context);
    assert_eq!(
        disposed.revision,
        Revision::new(unknown.revision.as_u64() + 1)
    );
    assert_eq!(disposed.observation_object_hash, Some(proof_hash));
    assert_eq!(disposed.dispatch_id, Some(source_dispatch));
    assert_eq!(
        disposed.broker_action_state,
        Some(ActionState::ObservedSuccess)
    );
    assert_eq!(disposition_conserved_rows(&store), stable);

    let action = c.action_id.to_string();
    let terminal = c.terminal_id.to_string();
    let lease = c.lease_id.to_string();
    let receipt_id = receipt.receipt_id.to_string();
    let command = receipt.command_id.to_string();
    let cursor = receipt.event_cursor;
    let revision = i64::try_from(expected_revision.as_u64()).unwrap();
    let (terminal_event, disposition_link, reconciled_event, run_events) = store
        .read_snapshot(move |conn, _| {
            let lease_state: String = conn.query_row(
                "SELECT state FROM resource_leases WHERE lease_id=?1",
                [lease],
                |row| row.get(0),
            )?;
            assert_eq!(lease_state, "released");
            let control: i64 = conn.query_row(
                "SELECT control_revision FROM terminal_sessions WHERE terminal_id=?1",
                [&terminal],
                |row| row.get(0),
            )?;
            assert_eq!(control, revision);
            let event = conn.query_row(
                "SELECT event_id,causation_kind,causation_id,payload_json FROM events
                 WHERE stream_id=?1 AND sequence=?2
                   AND event_type='TerminalReleaseDispositionRecorded'
                   AND aggregate_type='terminal_control' AND aggregate_id=?3
                   AND aggregate_revision=?4 AND command_id=?5",
                rusqlite::params![
                    cursor.stream_id.to_string(),
                    i64::try_from(cursor.sequence.as_u64()).unwrap(),
                    terminal,
                    revision,
                    command,
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )?;
            let link: Option<String> = conn.query_row(
                "SELECT disposition_event_id FROM terminal_release_intents WHERE action_id=?1",
                [&action],
                |row| row.get(0),
            )?;
            let reconciled: String = conn.query_row(
                "SELECT event_id FROM events WHERE event_type='ActionReconciled' AND aggregate_type='action' AND aggregate_id=?1 AND command_id=?2 AND causation_kind='command' AND causation_receipt_id=?3",
                rusqlite::params![action, command, receipt_id],
                |row| row.get(0),
            )?;
            let runs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM events WHERE event_type='EffectOutcomeResolved' AND command_id=?1",
                [command],
                |row| row.get(0),
            )?;
            Ok((event, link, reconciled, runs))
        })
        .unwrap();
    assert_eq!(disposition_link.as_deref(), Some(terminal_event.0.as_str()));
    assert_eq!(terminal_event.1, "event");
    assert_eq!(terminal_event.2, reconciled_event);
    assert_eq!(
        run_events, 0,
        "this fixture has no Run linked to the source action"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&terminal_event.3).unwrap(),
        json!({
            "source_action_id": c.action_id,
            "source_dispatch_id": source_dispatch,
            "source_receipt_id": c.receipt_id,
            "history_receipt_id": history_receipt.receipt_id,
            "observation_object_hash": proof_hash
        })
    );
    assert_eq!(
        store
            .inspect_command_receipt(&caller.actor_id, source_command)
            .unwrap(),
        source_receipt
    );
    assert_eq!(
        store
            .inspect_terminal_release_reconciliation_result(
                &caller,
                history_receipt.command_id,
                history_ref,
                PROJECT,
            )
            .unwrap()
            .value,
        history
    );
    let events = disposition_rows(&store, "SELECT event_id FROM events ORDER BY sequence");
    let replay = store
        .commit_terminal_release_reconciliation(caller.clone(), dispose_envelope, None)
        .unwrap();
    assert_eq!(replay.receipt(), receipt);
    assert_eq!(
        disposition_rows(&store, "SELECT event_id FROM events ORDER BY sequence"),
        events
    );
    assert_eq!(
        disposition_release_record(&store, &caller, source_command).revision,
        disposed.revision
    );
    assert_eq!(disposition_conserved_rows(&store), stable);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Cohesive terminal lifecycle ownership and conservation witness"
)]
fn t_f011_010_host_retirement_requires_complete_stop_and_exact_incarnation() {
    use terminal_allocations::terminal_lifecycle::TerminalHostExitObservation;
    use unleash_store::security_recovery_ext::{ProcessStopObservationInput, StopProcessRequest};
    struct RetirementCuts {
        fault: FailAt,
        race_armed: AtomicBool,
        arrived: std::sync::atomic::AtomicUsize,
        after_preparation: Barrier,
    }
    impl CutpointObserver for RetirementCuts {
        fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
            if point == StoreCutpoint::C10aAfterPrepPin && self.race_armed.load(Ordering::Acquire) {
                self.arrived.fetch_add(1, Ordering::AcqRel);
                self.after_preparation.wait();
            }
            self.fault.hit(point)
        }
    }
    for (direct, clear, survivors) in [
        (false, false, vec![]),
        (true, false, vec![456]),
        (true, true, vec![]),
    ] {
        let fault = Arc::new(RetirementCuts {
            fault: FailAt {
                armed: AtomicBool::new(false),
                point: StoreCutpoint::C1BeforeCommandCommit,
            },
            race_armed: AtomicBool::new(false),
            arrived: std::sync::atomic::AtomicUsize::new(0),
            after_preparation: Barrier::new(3),
        });
        let (store, _config, clock, preparation, _directory) = fixture(fault.clone());
        let terminal = 0xf011_f801;
        store
            .commit_command(request(&store, preparation.clone(), terminal))
            .unwrap();
        let initial = read(&store, terminal);
        clock.set_utc_ms(100);
        let marker = dispatch(&store, &initial);
        store
            .resolve_terminal_launch(resolution(&initial, marker))
            .unwrap();
        let resolved = read(&store, terminal);
        clock.set_utc_ms(105);
        let (launch, phase) =
            launch_observation_state_fixture(&store, &resolved, marker, 101, 103, false);
        store
            .commit_terminal_launch_observation(launch, phase)
            .unwrap();
        let c = &resolved.context;
        let revision = store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT revision FROM actions WHERE action_id=?1",
                    [c.action_id.to_string()],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .unwrap();
        store
            .stop_process(StopProcessRequest {
                command_id: unleash_domain::CommandId::from_u128(0xf011_f802),
                request_id: RequestId::from_u128(0xf011_f802),
                actor_id: c.actor_id.clone(),
                authority_generation: c.authority_generation,
                process_id: c.process_id,
                process_run_uuid: c.process_run_uuid,
                expected_revision: Revision::new(u64::try_from(revision).unwrap()),
                reason: "synthetic store-only stop fixture".into(),
            })
            .unwrap();
        store
            .record_process_stop_observation(ProcessStopObservationInput {
                process_id: c.process_id,
                process_run_uuid: c.process_run_uuid,
                project_id: PROJECT,
                direct_exit_code: direct.then_some(0),
                direct_exit_signal: None,
                direct_exit_observed: direct,
                group_signaled: true,
                remaining_group_pids: survivors,
                detached_or_unknown_descendants: vec![],
                confirmed_group_clear: clear,
                observation_note: "synthetic SQLite boundary, not a native exit proof".into(),
            })
            .unwrap();
        let proof = TerminalHostExitObservation {
            authority_generation: c.authority_generation,
            terminal_id: c.terminal_id,
            process_run_uuid: c.process_run_uuid,
            host_id: c.host_id,
            host_pid: 999,
            host_boot_identity: "synthetic-boot".into(),
            host_start_identity: "synthetic-start".into(),
        };
        let held = || {
            store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
            "SELECT COUNT(*) FROM capacity_reservations WHERE state IN ('held','reconciling')",[],
            |row|row.get::<_,i64>(0))?)
                })
                .unwrap()
        };
        if !direct || !clear {
            assert!(store.stopped_terminal_host_candidates().unwrap().is_empty());
            assert!(store.record_terminal_host_exit(proof).is_err());
            assert_eq!(held(), 3, "partial and unknown preserve all physical holds");
        } else {
            assert_eq!(store.stopped_terminal_host_candidates().unwrap().len(), 1);
            let mut wrong = proof.clone();
            wrong.process_run_uuid = ProcessRunUuid::from_u128(0xf011_f803);
            assert!(store.record_terminal_host_exit(wrong).is_err());
            assert_eq!(
                held(),
                3,
                "old or foreign incarnation cannot release capacity"
            );
            let mut independent = preparation;
            independent.purpose_key = "independent-live-allocation".into();
            store
                .commit_command(request(&store, independent, 0xf011_f804))
                .unwrap();
            assert_eq!(held(), 6);
            fault.fault.armed.store(true, Ordering::Release);
            assert!(store.record_terminal_host_exit(proof.clone()).is_err());
            assert_eq!(held(), 6, "failed publication rolls back every reservation");
            let preparation_pins = || {
                store.read_snapshot(|conn, _| Ok(conn.query_row(
                "SELECT COUNT(*) FROM object_pins WHERE owner_kind='terminal_disposition_observation' AND state IN ('held','reconciling')",
                [], |row| row.get::<_, i64>(0))?)).unwrap()
            };
            assert_eq!(
                preparation_pins(),
                0,
                "rolled back proof preparation is released"
            );
            fault.fault.armed.store(false, Ordering::Release);
            // Recreate a durable preparation left by an interrupted daemon,
            // then use the real object recovery primitive to mark it reconciling.
            let (orphan_hash, orphan_length): (String,i64)=store.read_snapshot(|conn,_| Ok(conn.query_row(
                "SELECT p.object_hash,o.byte_length FROM object_pins p JOIN object_records o ON o.object_hash=p.object_hash AND o.object_generation=p.object_generation
                 WHERE p.owner_kind='terminal_disposition_observation' AND p.owner_id=?1 ORDER BY p.rowid DESC LIMIT 1",
                [c.terminal_id.to_string()],|row|Ok((row.get(0)?,row.get(1)?)))?)).unwrap();
            let orphan = store
                .prepare_object(PrepareObjectRequest {
                    object_hash: orphan_hash.parse().unwrap(),
                    byte_length: u64::try_from(orphan_length).unwrap(),
                    media_type: "application/json".into(),
                    owner_kind: "terminal_disposition_observation".into(),
                    owner_id: c.terminal_id.to_string(),
                })
                .unwrap();
            store.reconcile_objects_and_deletions().unwrap();
            let orphan_state: String = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT state FROM object_pins WHERE pin_id=?1",
                        [orphan.pin_id],
                        |row| row.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(orphan_state, "reconciling");
            fault.race_armed.store(true, Ordering::Release);
            let barrier = Arc::new(Barrier::new(3));
            let contenders = (0..2)
                .map(|_| {
                    let store = store.clone();
                    let proof = proof.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        store.record_terminal_host_exit(proof)
                    })
                })
                .collect::<Vec<_>>();
            barrier.wait();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while fault.arrived.load(Ordering::Acquire) < 2 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "both retirement callers must prepare a durable pin"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(
                preparation_pins(),
                3,
                "both new preparations and the recovered orphan precede either retirement commit"
            );
            fault.after_preparation.wait();
            let committed = contenders
                .into_iter()
                .map(|thread| thread.join().unwrap().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                committed.iter().filter(|result| result.is_some()).count(),
                1
            );
            assert_eq!(
                preparation_pins(),
                0,
                "losing concurrent proof preparation is released"
            );
            assert_eq!(held(), 3, "only the stopped allocation was released");
            assert!(
                store.record_terminal_host_exit(proof).unwrap().is_none(),
                "replay is inert"
            );
            assert_eq!(held(), 3);
            assert_eq!(
                read(&store, terminal).state,
                TerminalAllocationState::Retired
            );
            let retained = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT COUNT(*) FROM processes WHERE state='exited'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .unwrap();
            assert_eq!(retained, 1);
        }
    }
}
