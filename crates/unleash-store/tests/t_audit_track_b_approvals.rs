// SPDX-License-Identifier: Apache-2.0
//! Targeted Track B store-level tests for Points 2 & 3 (`A04-105` & `A04-106`):
//! - Expired `ResolveActionApproval(Approve)` validates `expected_revision`, `approval_scope`,
//!   and `payload_digest` BEFORE returning `StaleFence` and NEVER mutates `SQLite` on invalid CAS/contract.
//! - Expired `ResolveActionApproval(Approve)` on `terminal_renewal_intents` rejects with
//!   `StaleFence` and `expire_terminal_renewal_if_lease_expired` cleanly disposes the intent.
//! - `ResolveActionApproval(Deny)` atomically retires undispatched `terminal_allocations`, releases
//!   its lease + 3 capacity reservations, and refuses pending `terminal_renewal_intents` in ONE
//!   single `SQLite` transaction.

#![expect(
    clippy::unwrap_used,
    reason = "Tests store ciblés avec fixtures synthétiques contrôlées"
)]

use serde_json::json;
use std::sync::Arc;
use unleash_domain::{
    ActionId, ActionOrigin, ActionState, ActorId, ApprovalScopeId, AuthorizationEvaluationId,
    CommandId, DispatchId, Fence, LineageFence, MissionId, ProjectId, RequestId, Revision,
    Sha256Digest, TerminalId, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, ProtocolVersion, ReceiptState, canonical_sha256, canonicalize_to_vec,
};
use unleash_store::terminal_allocations::terminal_renewal_types::{
    TerminalRenewalRecord, TerminalRenewalState, TerminalResizeRequest,
};
use unleash_store::*;
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};

const PROJECT: ProjectId = ProjectId::from_u128(0xB900_0001);
const MISSION: MissionId = MissionId::from_u128(0xB900_0002);

struct TestBench {
    store: UnleashStore,
    clock: Arc<ManualClock>,
    prep: TerminalAllocationPreparation,
    _dir: tempfile::TempDir,
}

fn configure_runtime_settings(
    store: &UnleashStore,
    lease_ttl_ms: u64,
) -> terminal_allocations::TerminalRuntimeSettings {
    let runtime: terminal_allocations::TerminalRuntimeSettings = serde_json::from_value(json!({
        "schema_version": 1,
        "profiles": [{"profile_id": "tb-store-prof", "version": 1, "variables": {"LANG": "C"}}],
        "max_hosts": 2,
        "max_processes": 2,
        "max_ptys": 2,
        "lease_ttl_ms": lease_ttl_ms
    }))
    .unwrap();
    let cmd_id = CommandId::from_u128(0xB900_FE01);
    let prepared_envs = runtime
        .profiles
        .iter()
        .map(|p| store.prepare_terminal_environment(p, cmd_id).unwrap())
        .collect::<Vec<_>>();
    let patch = SettingsPatch {
        extra_typed: Some(
            json!({"terminal_runtime": runtime, "__terminal_prepared": prepared_envs})
                .as_object()
                .unwrap()
                .clone(),
        ),
        ..SettingsPatch::default()
    };
    let actor = ActorId::new("uid:tb-alice").unwrap();
    let authority = store.active_authority_generation().unwrap();
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xB900_FE02),
                command_id: cmd_id,
                authority_generation: authority,
                actor_ref: None,
                project_id: None,
                aggregate_id: authority.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "SetSettings".into(),
                payload: json!({
                    "scope_kind": "user",
                    "scope_id": "default",
                    "patch": {"terminal_runtime": runtime}
                })
                .as_object()
                .unwrap()
                .clone(),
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
                patch,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    runtime
}

fn setup_bench(lease_ttl_ms: u64) -> TestBench {
    let dir = local_test_dir("track-b-approvals-store").unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let clock = Arc::new(ManualClock::new(100));
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = Arc::clone(&clock) as Arc<_>;
    cfg.id_generator = Arc::new(DeterministicIdGenerator::new(0xB900_030C));
    let store = UnleashStore::open(cfg).unwrap();
    store
        .register_principal("human-alice", "user", "uid:tb-alice")
        .unwrap();
    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let root_canon = root.canonicalize().unwrap().to_str().unwrap().to_owned();
    let saved_root = root_canon.clone();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT INTO projects(project_id,name,state,revision,created_at_ms,primary_root_path)
                 VALUES(?1,'track-b store fixture','active',2,?2,?3)",
                rusqlite::params![PROJECT.to_string(), now.as_i64(), saved_root],
            )?;
            tx.execute(
                "INSERT INTO missions(mission_id,project_id,owner_kind,owner_user_id,completion_policy,state,revision)
                 VALUES(?1,?2,'user','human-alice','human','active',1)",
                rusqlite::params![MISSION.to_string(), PROJECT.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    let runtime = configure_runtime_settings(&store, lease_ttl_ms);
    let profile = runtime.profiles.first().unwrap();
    let prep = TerminalAllocationPreparation {
        mission_id: MISSION,
        mission_revision: Revision::new(1),
        scope: TerminalAllocationScope::ProjectConfiguration {
            project_id: PROJECT,
            revision: Revision::new(2),
        },
        purpose_key: "tb-purpose".to_owned(),
        process_spec: NormalizedTerminalProcessSpec {
            program: "/bin/true".to_owned(),
            arguments: vec!["ok".to_owned()],
            requested_cwd: ".".to_owned(),
            cwd_canonical: root_canon,
            environment: TerminalEnvironmentRef {
                profile_id: profile.profile_id.clone(),
                version: profile.version,
                digest: profile.digest().unwrap(),
            },
            rows: 24,
            cols: 80,
            readiness_timeout_ms: 2_000,
        },
        auxiliary: runtime.pools(),
        lease_ttl_ms: runtime.lease_ttl_ms,
    };

    TestBench {
        store,
        clock,
        prep,
        _dir: dir,
    }
}

fn acquire_terminal(
    store: &UnleashStore,
    prep: TerminalAllocationPreparation,
    tid_n: u128,
    cmd_n: u128,
) -> TerminalAllocationRecord {
    let actor = ActorId::new("uid:tb-alice").unwrap();
    let tid = TerminalId::from_u128(tid_n);
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(cmd_n),
                command_id: CommandId::from_u128(cmd_n),
                authority_generation: store.active_authority_generation().unwrap(),
                actor_ref: Some(actor.to_string()),
                project_id: Some(PROJECT),
                aggregate_id: tid.as_uuid(),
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
                caller: CallerAuthority {
                    actor_id: actor,
                    role: CallerRole::PolicyAdmin,
                },
                terminal_id: tid,
                preparation: prep,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    store
        .inspect_terminal_allocation_snapshot(tid)
        .unwrap()
        .value
        .unwrap()
}

fn alloc_authorizing_phase(record: &TerminalAllocationRecord) -> BrokerPhaseRequest {
    let c = &record.context;
    let TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision,
    } = c.preparation.scope;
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
        "project_id": project_id,
        "verb": TERMINAL_ALLOCATION_VERB,
        "resource_refs": record.resource_refs(),
        "payload_digest": record.payload_digest(),
        "reconcile_strategy": "observe_then_decide",
        "effects_class": "process_exec",
        "scope_revision": revision,
        "policy_revision": c.policy_revision,
        "lineage_fence": fence,
        "action_deadline": c.lease_expires_at,
        "isolation_requirements": {"mode": "standard", "require_process_confinement": false, "required_capabilities": []},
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

fn mark_approval_required(
    store: &UnleashStore,
    first: &BrokerPhaseRequest,
    scope: &str,
) -> Revision {
    let committed = store.commit_broker_phase(first.clone()).unwrap();
    let BrokerPhase::Authorizing { intent } = first.phase.clone() else {
        unreachable!()
    };
    let approval_scope: ApprovalScopeId = scope.parse().unwrap();
    let res = store
        .commit_broker_phase(BrokerPhaseRequest {
            expected_revision: committed.revision,
            phase: BrokerPhase::Authorization {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                outcome: BrokerAuthorizationOutcome::ApprovalRequired {
                    action_id: intent.action_id,
                    approval_scope,
                    decision_ref: format!("guard-approval:{}", intent.action_id),
                    approval_digest: None,
                    expires_at_ms: None,
                    revision: Revision::INITIAL,
                },
                cause: BrokerAuthorizationCause::Evaluation,
            },
            ..first.clone()
        })
        .unwrap();
    res.revision
}

fn resolve_approval_cmd(
    store: &UnleashStore,
    cmd_n: u128,
    action_id: ActionId,
    expected_revision: Revision,
    approval_scope: &str,
    payload_digest: Sha256Digest,
    decision: ApprovalDecision,
) -> Result<CommitOutcome, StoreError> {
    let actor = ActorId::new("uid:tb-alice").unwrap();
    store.commit_command(CommitCommandRequest {
        actor_id: actor.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(cmd_n),
            command_id: CommandId::from_u128(cmd_n),
            authority_generation: store.active_authority_generation().unwrap(),
            actor_ref: None,
            project_id: Some(PROJECT),
            aggregate_id: action_id.as_uuid(),
            expected_revision,
            command_type: "ResolveActionApproval".to_owned(),
            payload: json!({
                "action_id": action_id,
                "approval_scope": approval_scope,
                "payload_digest": payload_digest,
                "decision": decision.as_str(),
                "reason": "store test decision"
            })
            .as_object()
            .unwrap()
            .clone(),
        },
        target_aggregate: AggregateKind::Action,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::ResolveActionApproval {
            action_id,
            caller: CallerAuthority {
                actor_id: actor,
                role: CallerRole::HumanOperator,
            },
            approval_scope: approval_scope.to_owned(),
            payload_digest,
            decision,
            reason: "store test decision".to_owned(),
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    })
}

fn publish_and_observe_terminal_launch(
    bench: &TestBench,
    record: &TerminalAllocationRecord,
    first: &BrokerPhaseRequest,
    intent_digest: Sha256Digest,
    dispatch_id: DispatchId,
    decision_ref: String,
    dispatched_rev: Revision,
) {
    let c = &record.context;
    let d = bench.store.daemon_state().unwrap();
    let observation = terminal_allocations::TerminalLaunchObservation {
        terminal_id: c.terminal_id,
        action_id: c.action_id,
        dispatch_id,
        context_digest: record.context_digest,
        host_id: c.host_id,
        process_run_uuid: c.process_run_uuid,
        pid: 456,
        pgid: 456,
        owner_uid: d.owner_uid,
        boot_identity: d.boot_identity,
        start_identity: "tb-start-456".into(),
        identity_backend: "macos_proc_pidinfo".into(),
        manifest_digest: Sha256Digest::from_bytes(b"tb-manifest"),
        effective_environment_digest: c.preparation.process_spec.environment.digest,
        durable_log_seq: 0,
        input_state: Some(
            terminal_allocations::terminal_acquisition_query::TerminalObservedInputState {
                last_confirmed_input_seq: 0,
                unknown_input_seqs: vec![],
            },
        ),
        observed_at_ms: TimestampMs::new(105),
        exit_code: None,
        exit_signal: None,
        exited: false,
    };
    let obs_hash = canonical_sha256(&observation).unwrap();
    let obs_bytes = canonicalize_to_vec(&observation).unwrap();
    let pin = bench
        .store
        .prepare_object(PrepareObjectRequest {
            object_hash: obs_hash,
            byte_length: obs_bytes.len() as u64,
            media_type: "application/json".into(),
            owner_kind: "terminal_launch_observation".into(),
            owner_id: c.terminal_id.to_string(),
        })
        .unwrap();
    bench
        .store
        .write_prepared_object_bytes(&pin, &obs_bytes)
        .unwrap();
    bench
        .store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: pin.pin_id,
            object_hash: obs_hash,
            object_generation: pin.object_generation,
            owner_kind: "terminal_launch_observation".into(),
            owner_id: c.terminal_id.to_string(),
            source_field: dispatch_id.to_string(),
        })
        .unwrap();
    bench.clock.set_utc_ms(110);
    bench
        .store
        .commit_terminal_launch_observation(
            observation,
            BrokerPhaseRequest {
                expected_revision: dispatched_rev,
                phase: BrokerPhase::Observation {
                    action_id: c.action_id,
                    intent_digest,
                    receipt: BrokerActionReceipt {
                        action_id: c.action_id,
                        evaluation_id: first.evaluation.evaluation_id,
                        dispatch_id,
                        decision_ref,
                        state: ActionState::ObservedSuccess,
                        output_digest: Some(obs_hash),
                        enforcement_refs: vec![],
                        remote_audit_ref: None,
                        remote_audit_unavailable: false,
                        observed_at_ms: TimestampMs::new(108),
                    },
                    observation_revision: Revision::new(1),
                    cause: BrokerObservationCause::Execution,
                    reason: None,
                },
                ..first.clone()
            },
        )
        .unwrap();
}

fn dispatch_and_observe_terminal(bench: &TestBench, record: &TerminalAllocationRecord) {
    let first = alloc_authorizing_phase(record);
    let committed = bench.store.commit_broker_phase(first.clone()).unwrap();
    let BrokerPhase::Authorizing { intent } = first.phase.clone() else {
        unreachable!()
    };
    let decision = BrokerAuthorizationDecision {
        action_id: intent.action_id,
        evaluation_id: first.evaluation.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "synthetic-allow".to_owned(),
        policy_revision: intent.policy_revision,
        scope_revision: intent.scope_revision,
        payload_digest: intent.payload_digest,
        expiry: Some(intent.action_deadline),
        applied_obligations: vec![],
        fallback_policy_ref: None,
        from_cache: false,
        executor: BrokerExecutor::Unleash,
    };
    let auth = bench
        .store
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
    let dispatch_id = DispatchId::from_uuid(record.context.process_id.as_uuid());
    let dispatched = bench
        .store
        .commit_broker_phase(BrokerPhaseRequest {
            expected_revision: auth.revision,
            phase: BrokerPhase::Dispatch {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                decision: decision.clone(),
                dispatch_id,
                fence: intent.lineage_fence,
            },
            ..first.clone()
        })
        .unwrap();
    let c = &record.context;
    bench
        .store
        .resolve_terminal_launch(ResolveTerminalLaunchRequest {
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
        })
        .unwrap();
    publish_and_observe_terminal_launch(
        bench,
        record,
        &first,
        intent.intent_digest,
        dispatch_id,
        decision.decision_ref,
        dispatched.revision,
    );
}

fn prepare_resize(
    store: &UnleashStore,
    alloc: &TerminalAllocationRecord,
    cmd_n: u128,
) -> TerminalRenewalRecord {
    let actor = alloc.context.actor_id.clone();
    let req = TerminalResizeRequest {
        terminal_id: alloc.context.terminal_id,
        process_run_uuid: alloc.context.process_run_uuid,
        lease_id: alloc.context.lease_id,
        fence: alloc.context.resource_fence,
        rows: 32,
        cols: 112,
    };
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(cmd_n),
                command_id: CommandId::from_u128(cmd_n),
                authority_generation: store.active_authority_generation().unwrap(),
                actor_ref: None,
                project_id: Some(PROJECT),
                aggregate_id: alloc.context.terminal_id.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "ResizeTerminal".into(),
                payload: serde_json::to_value(&req)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .clone(),
            },
            target_aggregate: AggregateKind::TerminalControl,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PrepareTerminalResize {
                caller: CallerAuthority {
                    actor_id: actor.clone(),
                    role: CallerRole::PolicyAdmin,
                },
                request: req,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    store
        .inspect_terminal_renewal_request(&actor, CommandId::from_u128(cmd_n))
        .unwrap()
        .value
        .unwrap()
}

fn renewal_authorizing_phase(record: &TerminalRenewalRecord) -> BrokerPhaseRequest {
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
        "verb": c.verb(),
        "resource_refs": [{"kind": "terminal", "value": c.terminal_id}],
        "payload_digest": record.context_digest,
        "reconcile_strategy": "observe_then_decide",
        "effects_class": "process_exec",
        "scope_revision": c.scope_revision,
        "policy_revision": c.policy_revision,
        "lineage_fence": fence,
        "action_deadline": c.previous_expires_at_ms,
        "isolation_requirements": {"mode": "standard", "require_process_confinement": false, "required_capabilities": []},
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
                action_deadline: c.previous_expires_at_ms,
                reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
                intent_digest: canonical_sha256(&manifest).unwrap(),
                manifest,
            },
        },
    }
}

fn assert_alloc_states_and_held_count(
    store: &UnleashStore,
    action_id: ActionId,
    expected_action: &str,
    expected_alloc: &str,
    expected_lease: &str,
    expected_held_reservations: i64,
) {
    store
        .read_snapshot(|conn, _| {
            let (a_st, t_st, l_st): (String, String, String) = conn.query_row(
                "SELECT a.state, t.state, l.state
                 FROM actions a
                 JOIN terminal_allocations t ON t.action_id = a.action_id
                 JOIN resource_leases l ON l.lease_id = t.lease_id
                 WHERE a.action_id = ?1",
                [action_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let held_res: i64 = conn.query_row(
                "SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                (a_st.as_str(), t_st.as_str(), l_st.as_str()),
                (expected_action, expected_alloc, expected_lease)
            );
            assert_eq!(held_res, expected_held_reservations);
            Ok(())
        })
        .unwrap();
}

#[test]
fn store_a04_105_expired_approve_with_bad_cas_scope_or_digest_does_not_mutate_db() {
    let bench = setup_bench(5_000);
    let record = acquire_terminal(&bench.store, bench.prep.clone(), 101, 1001);
    let scope = "00000000-0000-4000-8000-00000000b901";
    let action_rev = mark_approval_required(&bench.store, &alloc_authorizing_phase(&record), scope);

    // Advance past 5s lease TTL.
    bench.clock.advance_ms(30_000);

    // 1. Bad expected_revision -> RevisionConflict, ZERO DB mutation!
    let wrong_rev = resolve_approval_cmd(
        &bench.store,
        1002,
        record.context.action_id,
        action_rev.next(),
        scope,
        record.payload_digest(),
        ApprovalDecision::Approve,
    )
    .unwrap_err();
    assert!(matches!(wrong_rev, StoreError::RevisionConflict { .. }));

    // 2. Bad approval_scope -> ContractViolation, ZERO DB mutation!
    let wrong_scope = resolve_approval_cmd(
        &bench.store,
        1003,
        record.context.action_id,
        action_rev,
        "wrong:scope",
        record.payload_digest(),
        ApprovalDecision::Approve,
    )
    .unwrap_err();
    assert!(matches!(wrong_scope, StoreError::ContractViolation { .. }));

    // 3. Bad payload_digest -> ContractViolation, ZERO DB mutation!
    let wrong_digest = resolve_approval_cmd(
        &bench.store,
        1004,
        record.context.action_id,
        action_rev,
        scope,
        Sha256Digest::from_bytes(b"wrong-digest"),
        ApprovalDecision::Approve,
    )
    .unwrap_err();
    assert!(matches!(wrong_digest, StoreError::ContractViolation { .. }));

    // Confirm ZERO mutation happened during the 3 invalid requests!
    assert_alloc_states_and_held_count(
        &bench.store,
        record.context.action_id,
        "approval_required",
        "allocated",
        "held",
        3,
    );

    // 4. Valid CAS + scope + digest when expired -> StaleFence -> expire helper cleans everything!
    let stale_err = resolve_approval_cmd(
        &bench.store,
        1005,
        record.context.action_id,
        action_rev,
        scope,
        record.payload_digest(),
        ApprovalDecision::Approve,
    )
    .unwrap_err();
    assert!(matches!(stale_err, StoreError::StaleFence { .. }));

    let expired_tid = bench
        .store
        .expire_terminal_approval_if_lease_expired(record.context.action_id)
        .unwrap();
    assert_eq!(expired_tid, Some(record.context.terminal_id));

    assert_alloc_states_and_held_count(
        &bench.store,
        record.context.action_id,
        "cancelled",
        "retired",
        "released",
        0,
    );
}

#[test]
fn store_a04_106_single_tx_deny_retires_allocation_and_releases_holds_atomically() {
    let bench = setup_bench(60_000);

    // Part A: Pre-staged CAS proof pin -> SINGLE commit_command TX retires everything cleanly!
    let alloc_one = acquire_terminal(&bench.store, bench.prep.clone(), 201, 2001);
    let scope1 = "00000000-0000-4000-8000-00000000b902";
    let action_rev_one =
        mark_approval_required(&bench.store, &alloc_authorizing_phase(&alloc_one), scope1);

    let prep_pin = bench
        .store
        .prepare_undispatched_terminal_disposition_for_denial(alloc_one.context.action_id)
        .unwrap()
        .expect("undispatched allocation must prepare CAS proof pin");

    resolve_approval_cmd(
        &bench.store,
        2002,
        alloc_one.context.action_id,
        action_rev_one,
        scope1,
        alloc_one.payload_digest(),
        ApprovalDecision::Deny,
    )
    .unwrap();
    bench
        .store
        .release_unused_disposition_pin(prep_pin)
        .unwrap();

    // Immediately after that SINGLE commit_command TX (NO second transaction called!):
    bench
        .store
        .read_snapshot(|conn, _| {
            let (a_st, t_st, l_st, ev_ref): (String, String, String, Option<String>) = conn.query_row(
                "SELECT a.state, t.state, l.state, t.retirement_evidence_id
                 FROM actions a
                 JOIN terminal_allocations t ON t.action_id = a.action_id
                 JOIN resource_leases l ON l.lease_id = t.lease_id
                 WHERE a.action_id = ?1",
                [alloc_one.context.action_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(a_st, "denied");
            assert_eq!(t_st, "retired");
            assert_eq!(l_st, "released");
            assert!(ev_ref.is_some());

            let held_res: i64 = conn.query_row(
                "SELECT COUNT(*) FROM capacity_reservations WHERE state != 'released'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(held_res, 0);

            let held_pins: i64 = conn.query_row(
                "SELECT COUNT(*) FROM object_pins
                 WHERE owner_kind = 'terminal_disposition_observation' AND state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(held_pins, 0);
            Ok(())
        })
        .unwrap();

    // Part B: Direct commit_command(Deny) WITHOUT pre-staged CAS pin STILL releases lease + 3 holds atomically!
    let alloc_two = acquire_terminal(&bench.store, bench.prep.clone(), 202, 2003);
    let scope2 = "00000000-0000-4000-8000-00000000b903";
    let action_rev_two =
        mark_approval_required(&bench.store, &alloc_authorizing_phase(&alloc_two), scope2);
    resolve_approval_cmd(
        &bench.store,
        2004,
        alloc_two.context.action_id,
        action_rev_two,
        scope2,
        alloc_two.payload_digest(),
        ApprovalDecision::Deny,
    )
    .unwrap();
    bench
        .store
        .read_snapshot(|conn, _| {
            let l_st: String = conn.query_row(
                "SELECT state FROM resource_leases WHERE lease_id = ?1",
                [alloc_two.context.lease_id.to_string()],
                |r| r.get(0),
            )?;
            let unreleased_res: i64 = conn.query_row(
                "SELECT COUNT(*) FROM capacity_reservations WHERE state != 'released'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(l_st, "released");
            assert_eq!(unreleased_res, 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn store_a04_105_and_106_renewal_single_tx_deny_and_post_expiry_disposal() {
    let bench = setup_bench(5_000);
    let alloc = acquire_terminal(&bench.store, bench.prep.clone(), 301, 3001);
    dispatch_and_observe_terminal(&bench, &alloc);

    // Part 1 (A04-106 on terminal_renewal_intents): single-TX Deny refuses intent without second TX.
    let resize1 = prepare_resize(&bench.store, &alloc, 3002);
    let scope1 = "00000000-0000-4000-8000-00000000b904";
    let rev1 = mark_approval_required(&bench.store, &renewal_authorizing_phase(&resize1), scope1);
    resolve_approval_cmd(
        &bench.store,
        3003,
        resize1.context.action_id,
        rev1,
        scope1,
        resize1.context_digest,
        ApprovalDecision::Deny,
    )
    .unwrap();

    let after_deny = bench
        .store
        .inspect_terminal_renewal_action(resize1.context.action_id)
        .unwrap()
        .unwrap();
    assert_eq!(after_deny.state, TerminalRenewalState::Refused);
    assert_eq!(after_deny.broker_action_state, Some(ActionState::Denied));
    assert!(after_deny.dispatch_id.is_none());

    // Part 2 (A04-105 on terminal_renewal_intents): follow-up resize accepted -> expires -> stale + cleanup!
    let resize2 = prepare_resize(&bench.store, &alloc, 3004);
    let scope2 = "00000000-0000-4000-8000-00000000b905";
    let rev2 = mark_approval_required(&bench.store, &renewal_authorizing_phase(&resize2), scope2);

    bench.clock.advance_ms(30_000);

    // Bad revision must NOT mutate anything.
    let bad_rev = resolve_approval_cmd(
        &bench.store,
        3005,
        resize2.context.action_id,
        rev2.next(),
        scope2,
        resize2.context_digest,
        ApprovalDecision::Approve,
    )
    .unwrap_err();
    assert!(matches!(bad_rev, StoreError::RevisionConflict { .. }));

    // Valid expired Approve -> StaleFence -> expire helper cancels action & emits refusal event.
    let stale_err = resolve_approval_cmd(
        &bench.store,
        3006,
        resize2.context.action_id,
        rev2,
        scope2,
        resize2.context_digest,
        ApprovalDecision::Approve,
    )
    .unwrap_err();
    assert!(matches!(stale_err, StoreError::StaleFence { .. }));

    let cursor = bench
        .store
        .expire_terminal_renewal_if_lease_expired(resize2.context.action_id)
        .unwrap();
    assert!(cursor.is_some());

    let after_exp = bench
        .store
        .inspect_terminal_renewal_action(resize2.context.action_id)
        .unwrap()
        .unwrap();
    assert_eq!(after_exp.state, TerminalRenewalState::Refused);
    assert_eq!(after_exp.broker_action_state, Some(ActionState::Cancelled));
    assert!(after_exp.dispatch_id.is_none());
}
