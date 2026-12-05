// SPDX-License-Identifier: Apache-2.0
// REQ-SEC-007 / EXT-GUARD Lot 2 Part B
//! Tests TDD d'invalidation instantanée du cache `Allow` inter-brokers :
//! - Broker A et Broker B partageant `InMemoryBrokerJournal` (`cache_ttl = 60 s`)
//! - révocation d'un sujet sur Broker A invalide immédiatement le cache de Broker B (`SUBJECT_REVOKED`, 0 dispatch)
//! - révocation d'un autre sujet ou `SetPolicy` sur Broker A invalide l'epoch partagée sur Broker B (réévaluation forcée)
//! - suspension/reprise sur Broker A bloque puis force réévaluation sur Broker B sans cache résiduel
//! - révocation sur Broker A après `Allow` sur Broker B bloque `execute_authorized` (0 dispatch)

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionState, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BrokerConfig, CallerIdentity, ConfigureGuardCommand, EffectsClass,
    GuardMode, InMemoryBrokerJournal, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, NormalizedResourceRef, ResumeSubjectCommand,
    RevokeSubjectCommand, ScopeKind, SetPolicyCommand, StrictNoneAcceptedObligationChecker,
    SuspendSubjectCommand, TypedSubjectRef, compute_effective_authority,
};
use unleash_domain::{
    ActorId, AgentId, AttemptId, AuthorityGeneration, DaemonEpoch, DataLocality, Fence,
    IdGeneratorPort, InvocationId, LineageFence, ModelPolicy, ProjectId, ReconcileStrategy,
    Revision, TimestampMs,
};
use unleash_protocol::ReasonCode;
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicGuardDouble, DeterministicIdGenerator, ManualClock,
    ManualClockTimer, ScriptedGuardOutcome, SecretResolutionSpy, TestIsolationProbe,
    local_test_dir,
};

fn fence(val: u64) -> LineageFence {
    LineageFence::new(
        AuthorityGeneration::from_u128(17),
        DaemonEpoch::INITIAL,
        Fence::new(val),
    )
}

fn project_authority(
    project_id: ProjectId,
    root: PathBuf,
) -> unleash_action_broker::EffectiveAuthority {
    compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("project"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("fs.write")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![root]),
            allowed_network_hosts: None,
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

fn build_broker(
    clock: &Arc<ManualClock>,
    ids: &Arc<DeterministicIdGenerator>,
    journal: Arc<InMemoryBrokerJournal>,
) -> Arc<ActionBroker> {
    let timer = Arc::new(ManualClockTimer::new(clock.as_ref().clone()));
    let mut cfg = BrokerConfig::for_test(fence(1));
    cfg.cache_ttl = Duration::from_secs(60);
    Arc::new(ActionBroker::new(
        clock.clone(),
        clock.clone(),
        timer,
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        cfg,
        journal,
    ))
}

fn make_invocation_intent(
    ids: &DeterministicIdGenerator,
    clock: &ManualClock,
    project_id: ProjectId,
    authority: &unleash_action_broker::EffectiveAuthority,
    root: &std::path::Path,
    agent_u128: u128,
    tag: &str,
) -> ActionIntent {
    let payload = serde_json::json!({ "file": "shared.txt", "tag": tag });
    ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_invocation(
            ActorId::new(format!("user-{agent_u128}")).unwrap(),
            format!("inv:{tag}"),
            InvocationId::from_u128(agent_u128 + 1000),
            AttemptId::from_u128(agent_u128 + 2000),
            Some(AgentId::from_u128(agent_u128)),
            None,
            None,
        )
        .unwrap(),
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join("shared.txt"))],
        payload_digest: ActionIntent::compute_payload_digest(&payload).unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: fence(1),
        action_deadline: TimestampMs::new(clock.utc_ms() + 600_000),
        isolation_requirements: IsolationRequirements::from_authority(authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Inter-broker cache invalidation tests revocation, suspension, resume, policy change and pre-dispatch revocation together"
)]
async fn t_lot2_inter_broker_cache_invalidates_immediately_on_shared_journal() {
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(20_202));
    let dir = local_test_dir("lot2-inter-broker").unwrap();
    let root = dir.path().to_path_buf();
    let project_id = ProjectId::from_u128(202);
    let authority = project_authority(project_id, root.clone());
    let spy = Arc::new(BrokerExecutionSpy::new());
    let secret_spy = Arc::new(SecretResolutionSpy::in_memory());
    let shared_journal = Arc::new(InMemoryBrokerJournal::new());
    let admin = CallerIdentity::admin(ActorId::new("uid:501").unwrap());

    let guard_a = Arc::new(DeterministicGuardDouble::allowing_unconditional(
        clock.clone(),
    ));
    let guard_b = Arc::new(DeterministicGuardDouble::allowing_unconditional(
        clock.clone(),
    ));
    let broker_a = build_broker(&clock, &ids, Arc::clone(&shared_journal));
    let broker_b = build_broker(&clock, &ids, Arc::clone(&shared_journal));

    for (broker, guard) in [(&broker_a, &guard_a), (&broker_b, &guard_b)] {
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

    // 1. Broker B met en cache `Allow` pour Agent 1 (60 s TTL), puis réutilise depuis son cache.
    let agent_1 = AgentId::from_u128(101);
    let b_i1 = make_invocation_intent(&ids, &clock, project_id, &authority, &root, 101, "same");
    assert!(matches!(
        broker_b.authorize_action(b_i1, &authority).await.unwrap(),
        AuthorizationOutcome::Authorized(ref d) if !d.from_cache
    ));
    assert_eq!(guard_b.evaluate_call_count(), 1);

    let b_i2 = make_invocation_intent(&ids, &clock, project_id, &authority, &root, 101, "same");
    assert!(matches!(
        broker_b.authorize_action(b_i2, &authority).await.unwrap(),
        AuthorizationOutcome::Authorized(ref d) if d.from_cache
    ));
    assert_eq!(guard_b.evaluate_call_count(), 1);

    // Cache secondaire sur Broker B pour Agent 2 (sujet indépendant, même epoch).
    let agent_2 = AgentId::from_u128(202);
    let b_other1 =
        make_invocation_intent(&ids, &clock, project_id, &authority, &root, 202, "same-2");
    assert!(matches!(
        broker_b.authorize_action(b_other1, &authority).await.unwrap(),
        AuthorizationOutcome::Authorized(ref d) if !d.from_cache
    ));
    assert_eq!(guard_b.evaluate_call_count(), 2);

    // 2. Broker A révoque Agent 1 -> Broker B DOIT invalider son cache instantanément (zéro attente TTL)
    //    et rejeter immédiatement en SUBJECT_REVOKED sans réutiliser ni ré-exécuter.
    broker_a
        .revoke_subject(
            &admin,
            RevokeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent_1),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("compromised agent 1 on broker A"),
            },
        )
        .await
        .unwrap();

    let b_i3 = make_invocation_intent(&ids, &clock, project_id, &authority, &root, 101, "same");
    let denied_id = b_i3.action_id;
    let err = broker_b
        .authorize_action(b_i3, &authority)
        .await
        .unwrap_err();
    assert_eq!(
        err.to_ipc_error(None).reason_code,
        Some(ReasonCode::SubjectRevoked)
    );
    assert_eq!(broker_b.action_state(denied_id), Some(ActionState::Denied));
    assert_eq!(guard_b.evaluate_call_count(), 2);

    // 3. L'epoch de révocation ayant avancé sur le journal partagé, l'entrée en cache de Agent 2
    //    sur Broker B est également invalidée immédiatement -> réévaluation obligatoire au garde!
    guard_b.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(60_000),
        constraints: Vec::new(),
    });
    let b_other2 =
        make_invocation_intent(&ids, &clock, project_id, &authority, &root, 202, "same-2");
    assert!(matches!(
        broker_b.authorize_action(b_other2, &authority).await.unwrap(),
        AuthorizationOutcome::Authorized(ref d) if !d.from_cache
    ));
    assert_eq!(guard_b.evaluate_call_count(), 3);

    // 4. Broker A suspend Agent 2 -> Broker B refuse immédiatement (`SubjectSuspended`), puis Broker A lève
    //    la suspension -> Broker B ne réutilise aucun ancien cache et réévalue via GuardPort.
    broker_a
        .suspend_subject(
            &admin,
            SuspendSubjectCommand {
                subject: TypedSubjectRef::Agent(agent_2),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("pause from broker A"),
            },
        )
        .await
        .unwrap();
    let b_susp = make_invocation_intent(&ids, &clock, project_id, &authority, &root, 202, "same-2");
    let susp_err = broker_b
        .authorize_action(b_susp, &authority)
        .await
        .unwrap_err();
    assert_eq!(
        susp_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::SubjectSuspended)
    );
    assert_eq!(guard_b.evaluate_call_count(), 3);

    broker_a
        .resume_subject(
            &admin,
            ResumeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent_2),
                project_id: Some(project_id),
                expected_revision: Revision::new(1),
                reason: String::from("resume from broker A"),
            },
        )
        .await
        .unwrap();
    guard_b.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(60_000),
        constraints: Vec::new(),
    });
    let b_resumed =
        make_invocation_intent(&ids, &clock, project_id, &authority, &root, 202, "same-2");
    let AuthorizationOutcome::Authorized(dec_resumed) = broker_b
        .authorize_action(b_resumed, &authority)
        .await
        .unwrap()
    else {
        panic!("expected authorized");
    };
    assert!(!dec_resumed.from_cache);
    assert_eq!(guard_b.evaluate_call_count(), 4);

    // 5. Révocation sur Broker A APRÈS Allow sur Broker B et AVANT execute_authorized -> bloqué fail-closed!
    broker_a
        .revoke_subject(
            &admin,
            RevokeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent_2),
                project_id: Some(project_id),
                expected_revision: Revision::new(2),
                reason: String::from("pre-dispatch revocation from broker A"),
            },
        )
        .await
        .unwrap();
    let exec_err = broker_b
        .execute_authorized(
            dec_resumed.action_id,
            &dec_resumed.decision_ref,
            fence(1),
            &authority,
            spy.as_ref(),
            secret_spy.as_ref(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        exec_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::SubjectRevoked)
    );
    assert_eq!(
        broker_b.action_state(dec_resumed.action_id),
        Some(ActionState::Denied)
    );
    spy.assert_zero_dispatches();
    secret_spy.assert_zero_secret_resolutions();

    // 6. Changement de politique (`SetPolicy`) sur Broker A invalide le cache sur Broker B pour Agent 3!
    let b_a3_1 = make_invocation_intent(&ids, &clock, project_id, &authority, &root, 303, "pol");
    assert!(matches!(
        broker_b.authorize_action(b_a3_1, &authority).await.unwrap(),
        AuthorizationOutcome::Authorized(ref d) if !d.from_cache
    ));
    assert_eq!(guard_b.evaluate_call_count(), 5);

    broker_a
        .set_policy(
            &admin,
            SetPolicyCommand {
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                isolation_mode: IsolationMode::Standard,
                reason: String::from("policy update on broker A"),
            },
        )
        .unwrap();

    guard_b.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(60_000),
        constraints: Vec::new(),
    });
    let b_a3_2 = make_invocation_intent(&ids, &clock, project_id, &authority, &root, 303, "pol");
    assert!(matches!(
        broker_b.authorize_action(b_a3_2, &authority).await.unwrap(),
        AuthorizationOutcome::Authorized(ref d) if !d.from_cache
    ));
    assert_eq!(guard_b.evaluate_call_count(), 6);
}

#[tokio::test]
async fn t_f017_shared_governance_sync_fails_closed_without_local_mutation() {
    use unleash_action_broker::{
        ActionBrokerError, BrokerJournalEntry, BrokerJournalError, BrokerJournalPort,
        SharedSubjectGovernanceStatus,
    };

    struct FailingGovernanceJournal;
    impl BrokerJournalPort for FailingGovernanceJournal {
        fn record_subject_governance<'a>(
            &'a self,
            _actor_id: &'a str,
            _subject_key: &'a str,
            _project_id: Option<ProjectId>,
            _status: SharedSubjectGovernanceStatus,
        ) -> unleash_action_broker::BoxFuture<'a, Result<(), BrokerJournalError>> {
            Box::pin(async { Err(BrokerJournalError) })
        }

        fn append<'a>(
            &'a self,
            _entry: &'a BrokerJournalEntry,
        ) -> unleash_action_broker::BoxFuture<'a, Result<(), BrokerJournalError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let ids = Arc::new(DeterministicIdGenerator::new(79_000));
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let project_id = ProjectId::from_u128(79);
    let admin = CallerIdentity::admin(ActorId::new("human:admin-gov").unwrap());
    let agent = AgentId::from_u128(7901);

    let failing_broker = Arc::new(ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(fence(1)),
        Arc::new(FailingGovernanceJournal),
    ));
    let err_revoke = failing_broker
        .revoke_subject(
            &admin,
            RevokeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("shared journal down"),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_revoke,
        ActionBrokerError::ContractViolation {
            terminal_immutable: false,
            ..
        }
    ));

    let err_suspend = failing_broker
        .suspend_subject(
            &admin,
            SuspendSubjectCommand {
                subject: TypedSubjectRef::Agent(agent),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("still initial revision"),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_suspend,
        ActionBrokerError::ContractViolation {
            terminal_immutable: false,
            ..
        }
    ));
}

#[tokio::test]
async fn t_f017_shared_revocation_prevents_peer_broker_split_brain() {
    use unleash_action_broker::{
        ActionBrokerError, BrokerJournalPort, SharedGovernanceSnapshot,
        SharedSubjectGovernanceStatus,
    };

    let ids = Arc::new(DeterministicIdGenerator::new(79_500));
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let project_id = ProjectId::from_u128(79);
    let admin = CallerIdentity::admin(ActorId::new("human:admin-gov").unwrap());
    let agent = AgentId::from_u128(7902);

    let shared_journal = Arc::new(InMemoryBrokerJournal::new());
    let broker_a = build_broker(&clock, &ids, Arc::clone(&shared_journal));
    let broker_b = build_broker(&clock, &ids, Arc::clone(&shared_journal));

    broker_a
        .revoke_subject(
            &admin,
            RevokeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("revoked permanently on broker A"),
            },
        )
        .await
        .unwrap();

    let b_suspend_err = broker_b
        .suspend_subject(
            &admin,
            SuspendSubjectCommand {
                subject: TypedSubjectRef::Agent(agent),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("must not split-brain"),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        b_suspend_err,
        ActionBrokerError::SubjectRevoked { .. }
    ));

    let b_resume_err = broker_b
        .resume_subject(
            &admin,
            ResumeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("must not resurrect"),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        b_resume_err,
        ActionBrokerError::SubjectRevoked { .. }
    ));

    let snap: SharedGovernanceSnapshot = shared_journal
        .read_governance_state(
            &[TypedSubjectRef::Agent(agent).canonical_key()],
            Some(project_id),
        )
        .await
        .unwrap();
    assert!(matches!(
        snap.blocked_subject,
        Some((_, SharedSubjectGovernanceStatus::Revoked { .. }))
    ));
}
