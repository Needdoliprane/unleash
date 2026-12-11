// SPDX-License-Identifier: Apache-2.0
// T-F017-008 / REQ-SEC-008
//! Tests TDD de la résolution d'approbation Phase 2 distante (`ResolveActionApproval`) :
//! circuit local vs appel distant Phase 2 (`previous_evaluation_id` + `approval_resolution`),
//! révocation entre Phase 1 et Phase 2, échec fermé (`Unavailable`, `GuardOptional`, divergence
//! humaine/garde, `409 Conflict`) et rejeu sans double appel en perte d'ACK journal.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, ActionProvenance, ActionState, ActionSubject,
    ApprovalDecision, AuthorityLayer, AuthorizationCause, AuthorizationOutcome, BrokerConfig,
    BrokerJournalEntry, CallerIdentity, ConfigureGuardCommand, EffectsClass, GuardCapabilities,
    GuardMappingProfile, GuardMode, InMemoryBrokerJournal, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, NormalizedResourceRef, ResolveActionApprovalCommand,
    RevokeSubjectCommand, ScopeKind, TypedSubjectRef, compute_effective_authority,
};
use unleash_domain::{
    ActorId, AgentId, ApprovalScopeId, AttemptId, AuthorityGeneration, DaemonEpoch, DataLocality,
    Fence, IdGeneratorPort, InvocationId, LineageFence, ModelPolicy, ProjectId, ReceiptId,
    ReconcileStrategy, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::ReasonCode;
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicGuardDouble, DeterministicIdGenerator, ManualClock,
    ManualClockTimer, ScriptedGuardOutcome, SecretResolutionSpy, TestIsolationProbe,
    local_test_dir,
};

fn test_fence() -> LineageFence {
    LineageFence::new(
        AuthorityGeneration::from_u128(30),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    )
}

fn remote_approval_capabilities() -> GuardCapabilities {
    GuardCapabilities {
        protocol_version: String::from("unleash.guard_port.v1"),
        mapping_profile: GuardMappingProfile::Qualified {
            profile_id: String::from("unleash.guard_mapping.approval_v1"),
            version: 1,
            supported_obligations: BTreeSet::new(),
            supports_remote_approval: true,
        },
        supports_revocation: true,
        supports_suspend_resume: false,
        supports_execute_authorized_action: false,
        supports_remote_approval: true,
        supports_remote_policy_write: false,
        supports_policy_summary: true,
        supports_audit_reference: true,
        supported_obligations: BTreeSet::new(),
    }
}

#[tokio::test]
async fn t_lot3_remote_phase2_approve_deny_revocation_unavailable_and_local_circuit() {
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(3001));
    let dir = local_test_dir("lot3-remote-approval").unwrap();
    let root = dir.path().to_path_buf();
    let project_id = ProjectId::from_u128(3030);
    let agent_id = AgentId::from_u128(3031);

    let authority = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("lot3-mandate"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("fs.write")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![root.clone()]),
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
    );

    let journal = Arc::new(InMemoryBrokerJournal::new());
    let spy = Arc::new(BrokerExecutionSpy::new());
    let secret_spy = Arc::new(SecretResolutionSpy::in_memory());
    let fallback = Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
        "policy.local.fallback.v1",
    ]));

    let build_broker = |j: Arc<InMemoryBrokerJournal>| {
        ActionBroker::new(
            clock.clone(),
            clock.clone(),
            Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
            ids.clone(),
            Arc::new(TestIsolationProbe::standard_available()),
            Arc::clone(&spy) as Arc<_>,
            Arc::clone(&fallback) as Arc<_>,
            BrokerConfig::for_test(test_fence()),
            j,
        )
    };

    let broker = build_broker(Arc::clone(&journal));
    let broker_admin = build_broker(Arc::clone(&journal));
    let admin = CallerIdentity::admin(ActorId::new("human:approver-1").unwrap());
    let caps = remote_approval_capabilities();
    let double = Arc::new(DeterministicGuardDouble::with_capabilities(
        clock.clone(),
        caps.clone(),
    ));
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard.internal:8443")),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: Some(caps.mapping_profile.clone()),
                ..ConfigureGuardCommand::default()
            },
            Some(double.clone()),
        )
        .await
        .unwrap();

    let make_intent = |tag: &str| ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_invocation(
            ActorId::new("user:op-3").unwrap(),
            String::from("inv:lot3"),
            InvocationId::from_u128(3101),
            AttemptId::from_u128(3102),
            Some(agent_id),
            None,
            None,
        )
        .unwrap(),
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join(format!("{tag}.txt")))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"tag": tag}))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: TimestampMs::new(clock.utc_ms() + 120_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    // 1. Phase 1 RequireApproval -> Phase 2 Approve distant :
    //    nouvel evaluation_id, appel GuardPort Phase 2 réel, TTL résiduel respecté, 1 dispatch exact.
    let scope_1 = ApprovalScopeId::from_u128(30001);
    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: scope_1,
        reason: String::from("validation distante requise"),
    });
    double.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(15_000),
        constraints: Vec::new(),
    });
    let intent_ok = make_intent("ok");
    let id_ok = intent_ok.action_id;
    let digest_ok = intent_ok.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        evaluation_id: eval_p1,
        approval_scope,
        decision_ref: ref_p1,
        revision: rev_ok,
        ..
    } = broker
        .authorize_action(intent_ok, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu en Phase 1");
    };
    assert_eq!(double.evaluate_call_count(), 1);

    let receipt_ok = ReceiptId::from_u128(9001);
    let cmd_digest_ok = Sha256Digest::from_bytes(b"resolve-ok");
    let dec_p2 = broker
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: receipt_ok,
                decision_command_digest: cmd_digest_ok,
                action_id: id_ok,
                approval_scope,
                payload_digest: digest_ok,
                decision: ApprovalDecision::Approve,
                expected_revision: rev_ok,
                reason: String::from("approuvé pour exécution"),
            },
        )
        .await
        .unwrap();
    assert_eq!(double.evaluate_call_count(), 2);
    assert_ne!(dec_p2.evaluation_id, eval_p1);
    assert_eq!(dec_p2.decision_ref.as_str(), "guard-dec-2");
    assert_eq!(
        dec_p2.expiry,
        Some(TimestampMs::new(clock.utc_ms() + 15_000))
    );
    let recorded = double.recorded_evaluate_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].action_id, recorded[0].action_id);
    assert_eq!(recorded[1].payload_digest, recorded[0].payload_digest);
    assert_eq!(recorded[1].verb, recorded[0].verb);
    assert_eq!(recorded[1].resource_refs, recorded[0].resource_refs);
    assert_eq!(
        recorded[1].subject.invocation_id,
        recorded[0].subject.invocation_id
    );
    assert_eq!(
        recorded[1].previous_evaluation_id.as_deref(),
        Some(ref_p1.as_str())
    );
    let resolution = recorded[1]
        .approval_resolution
        .as_ref()
        .expect("approval_resolution requise en Phase 2");
    assert_eq!(resolution.previous_evaluation_id, ref_p1.as_str());
    assert_eq!(resolution.approval_id, receipt_ok.to_string());
    assert_eq!(resolution.decision, ApprovalDecision::Approve);
    assert_eq!(resolution.actor_id, admin.actor_id);
    assert_eq!(resolution.note.as_deref(), Some("approuvé pour exécution"));
    assert!(resolution.decided_at_ms.as_i64() > 0);
    let journal_entries = journal.entries();
    assert!(journal_entries.iter().any(|entry| matches!(
        entry,
        BrokerJournalEntry::Authorization {
            evaluation,
            cause: AuthorizationCause::HumanApproval { decision_receipt_id, .. },
            ..
        } if *decision_receipt_id == receipt_ok
            && evaluation.evaluation_id == dec_p2.evaluation_id
            && evaluation.previous_evaluation_id == Some(eval_p1)
    )));
    assert_ne!(ref_p1, dec_p2.decision_ref);

    let exec_receipt = broker
        .execute_authorized(
            id_ok,
            &dec_p2.decision_ref,
            test_fence(),
            &authority,
            spy.as_ref(),
            secret_spy.as_ref(),
        )
        .await
        .unwrap();
    assert_eq!(exec_receipt.evaluation_id, dec_p2.evaluation_id);
    assert_eq!(spy.dispatch_count(), 1);

    // 2. Phase 2 GuardUnavailable sous GuardOptional -> AUCUN repli allow, reste ApprovalRequired,
    //    puis réussite lorsque le garde revient.
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard.internal:8443")),
                guard_mode: Some(GuardMode::GuardOptional {
                    fallback_policy_ref: String::from("policy.local.fallback.v1"),
                }),
                mapping_profile: Some(caps.mapping_profile.clone()),
                ..ConfigureGuardCommand::default()
            },
            Some(double.clone()),
        )
        .await
        .unwrap();

    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(30002),
        reason: String::from("approbation sous guard_optional"),
    });
    double.push_outcome(ScriptedGuardOutcome::Unavailable {
        reason: String::from("guard temporairement indisponible"),
    });
    let intent_unavail = make_intent("unavail");
    let id_unavail = intent_unavail.action_id;
    let digest_unavail = intent_unavail.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope: scope_unavail,
        revision: rev_unavail,
        ..
    } = broker
        .authorize_action(intent_unavail, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu");
    };
    let cmd_unavail = ResolveActionApprovalCommand {
        decision_receipt_id: ReceiptId::from_u128(9002),
        decision_command_digest: Sha256Digest::from_bytes(b"resolve-unavail"),
        action_id: id_unavail,
        approval_scope: scope_unavail,
        payload_digest: digest_unavail,
        decision: ApprovalDecision::Approve,
        expected_revision: rev_unavail,
        reason: String::from("essai pendant panne"),
    };
    let unavail_err = broker
        .resolve_action_approval(&admin, cmd_unavail.clone())
        .await
        .unwrap_err();
    assert_eq!(
        unavail_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::GuardUnavailable)
    );
    assert_eq!(
        broker.action_state(id_unavail),
        Some(ActionState::ApprovalRequired),
        "Phase 2 indisponible doit rester ApprovalRequired et ne jamais basculer en fallback allow"
    );
    assert_eq!(spy.dispatch_count(), 1);

    // Le garde revient -> même commande relancée aboutit en Phase 2 Allow.
    double.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(10_000),
        constraints: Vec::new(),
    });
    let retry_dec = broker
        .resolve_action_approval(&admin, cmd_unavail)
        .await
        .unwrap();
    assert_eq!(
        broker.action_state(id_unavail),
        Some(ActionState::Authorized)
    );
    assert_eq!(retry_dec.fallback_policy_ref, None);

    // 3. Phase 2 Deny et protection contre un garde renvoyant Allow malgré Deny humain.
    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(30003),
        reason: String::from("confirmation refus"),
    });
    double.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(10_000),
        constraints: Vec::new(),
    });
    let intent_deny_mismatch = make_intent("deny-mismatch");
    let id_deny_mismatch = intent_deny_mismatch.action_id;
    let digest_deny_mismatch = intent_deny_mismatch.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope: scope_dm,
        revision: rev_dm,
        ..
    } = broker
        .authorize_action(intent_deny_mismatch, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu");
    };
    let deny_err = broker
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(9003),
                decision_command_digest: Sha256Digest::from_bytes(b"resolve-deny-mismatch"),
                action_id: id_deny_mismatch,
                approval_scope: scope_dm,
                payload_digest: digest_deny_mismatch,
                decision: ApprovalDecision::Deny,
                expected_revision: rev_dm,
                reason: String::from("refus opérateur impératif"),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        deny_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::GuardDenied)
    );
    assert_eq!(
        broker.action_state(id_deny_mismatch),
        Some(ActionState::Denied)
    );
    assert_eq!(spy.dispatch_count(), 1);

    // 4. Circuit local lorsque repassé en BrokerOnly avant résolution -> 0 nouvel appel Guard.
    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(30004),
        reason: String::from("passage local avant décision"),
    });
    let intent_local = make_intent("local-circuit");
    let id_local = intent_local.action_id;
    let digest_local = intent_local.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope: scope_local,
        revision: rev_local,
        ..
    } = broker
        .authorize_action(intent_local, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu");
    };
    let evals_before_local = double.evaluate_call_count();
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: None,
                guard_mode: Some(GuardMode::BrokerOnly),
                ..ConfigureGuardCommand::default()
            },
            None,
        )
        .await
        .unwrap();
    let local_dec = broker
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(9004),
                decision_command_digest: Sha256Digest::from_bytes(b"resolve-local"),
                action_id: id_local,
                approval_scope: scope_local,
                payload_digest: digest_local,
                decision: ApprovalDecision::Approve,
                expected_revision: rev_local,
                reason: String::from("approbation circuit local"),
            },
        )
        .await
        .unwrap();
    assert_eq!(double.evaluate_call_count(), evals_before_local);
    assert!(local_dec.decision_ref.as_str().starts_with("approval:"));

    // 5. Divergence de contexte Phase 2 (409 APPROVAL_STATE_CONFLICT) -> fail-closed Denied, 0 dispatch.
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard.internal:8443")),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: Some(caps.mapping_profile.clone()),
                ..ConfigureGuardCommand::default()
            },
            Some(double.clone()),
        )
        .await
        .unwrap();
    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(30006),
        reason: String::from("conflit contexte attendu"),
    });
    double.push_outcome(ScriptedGuardOutcome::Conflict {
        code: String::from("APPROVAL_STATE_CONFLICT"),
        detail: String::from("approval context mismatch"),
    });
    let intent_conflict = make_intent("conflict-409");
    let id_conflict = intent_conflict.action_id;
    let digest_conflict = intent_conflict.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope: scope_conflict,
        revision: rev_conflict,
        ..
    } = broker
        .authorize_action(intent_conflict, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu");
    };
    let conflict_err = broker
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(9006),
                decision_command_digest: Sha256Digest::from_bytes(b"resolve-conflict"),
                action_id: id_conflict,
                approval_scope: scope_conflict,
                payload_digest: digest_conflict,
                decision: ApprovalDecision::Approve,
                expected_revision: rev_conflict,
                reason: String::from("tentative sur contexte périmé"),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        conflict_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::ContractRejected)
    );
    assert_eq!(broker.action_state(id_conflict), Some(ActionState::Denied));
    assert_eq!(spy.dispatch_count(), 1);

    // 6. Révocation entre Phase 1 et Phase 2 sur journal partagé -> SUBJECT_REVOKED avant appel Phase 2.
    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(30005),
        reason: String::from("sera révoqué avant Phase 2"),
    });
    let intent_rev = make_intent("revoked-between-phases");
    let id_rev = intent_rev.action_id;
    let digest_rev = intent_rev.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope: scope_rev,
        revision: rev_rev,
        ..
    } = broker
        .authorize_action(intent_rev, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu");
    };
    let evals_before_rev = double.evaluate_call_count();
    broker_admin
        .revoke_subject(
            &admin,
            RevokeSubjectCommand {
                subject: TypedSubjectRef::Agent(agent_id),
                project_id: Some(project_id),
                expected_revision: Revision::INITIAL,
                reason: String::from("agent révoqué entre Phase 1 et Phase 2"),
            },
        )
        .await
        .unwrap();
    let rev_err = broker
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(9005),
                decision_command_digest: Sha256Digest::from_bytes(b"resolve-after-revoke"),
                action_id: id_rev,
                approval_scope: scope_rev,
                payload_digest: digest_rev,
                decision: ApprovalDecision::Approve,
                expected_revision: rev_rev,
                reason: String::from("doit être refusé"),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        rev_err.to_ipc_error(None).reason_code,
        Some(ReasonCode::SubjectRevoked)
    );
    assert_eq!(double.evaluate_call_count(), evals_before_rev);
    assert_eq!(broker.action_state(id_rev), Some(ActionState::Denied));
    assert_eq!(spy.dispatch_count(), 1);
    let _ = Duration::from_secs(0);
}

#[tokio::test]
async fn t_f017_remote_approval_rejects_unsupported_capabilities_and_guard_revision_drift() {
    use unleash_action_broker::ActionBrokerError;

    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(82_000));
    let tmp = local_test_dir("f017-remote-approval-cap").unwrap();
    let root = tmp.path().to_path_buf();
    let project_id = ProjectId::from_u128(82);
    let agent_id = AgentId::from_u128(8201);
    let admin = CallerIdentity::admin(ActorId::new("human:approver-cap").unwrap());
    let authority = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("cap-mandate"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("fs.write")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![root.clone()]),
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
    );

    let spy = Arc::new(BrokerExecutionSpy::new());
    let fallback = Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
        "policy.local.fallback.v1",
    ]));
    let broker = ActionBroker::new(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::clone(&spy) as Arc<_>,
        Arc::clone(&fallback) as Arc<_>,
        BrokerConfig::for_test(test_fence()),
        Arc::new(InMemoryBrokerJournal::new()),
    );

    let make_intent = |tag: &str| ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_invocation(
            ActorId::new("user:cap-op").unwrap(),
            format!("inv:{tag}"),
            InvocationId::from_u128(82_101),
            AttemptId::from_u128(82_102),
            Some(agent_id),
            None,
            None,
        )
        .unwrap(),
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join(format!("{tag}.txt")))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"tag": tag}))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: TimestampMs::new(1_767_225_600_000 + 600_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    // 1. Garde négocié avec supports_remote_approval=false -> RequireApproval refusé fail-closed
    //    dès la Phase 1 (zéro bascule silencieuse vers resolve_action_approval_local).
    let mut caps_no_approval = remote_approval_capabilities();
    caps_no_approval.supports_remote_approval = false;
    let double_no_approval = Arc::new(DeterministicGuardDouble::with_capabilities(
        clock.clone(),
        caps_no_approval.clone(),
    ));
    double_no_approval.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(82_001),
        reason: String::from("unexpected require_approval"),
    });
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard-no-approval.local:8443")),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: Some(caps_no_approval.mapping_profile.clone()),
                ..ConfigureGuardCommand::default()
            },
            Some(double_no_approval),
        )
        .await
        .unwrap();

    let intent_no_cap = make_intent("no-cap");
    let no_cap_id = intent_no_cap.action_id;
    let err_no_cap = broker
        .authorize_action(intent_no_cap, &authority)
        .await
        .unwrap_err();
    assert!(matches!(
        err_no_cap,
        ActionBrokerError::GuardApprovalUnsupported { .. }
    ));
    assert_eq!(broker.action_state(no_cap_id), Some(ActionState::Denied));

    // 2. Si configure_guard change la révision du garde entre Phase 1 et Phase 2 (toujours en
    //    GuardRequired), resolve_action_approval échoue AVANT tout appel réseau Phase 2.
    let caps_ok = remote_approval_capabilities();
    let double_ok = Arc::new(DeterministicGuardDouble::with_capabilities(
        clock.clone(),
        caps_ok.clone(),
    ));
    double_ok.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(82_002),
        reason: String::from("phase 1 ok"),
    });
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard-ok.local:8443")),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: Some(caps_ok.mapping_profile.clone()),
                ..ConfigureGuardCommand::default()
            },
            Some(double_ok.clone()),
        )
        .await
        .unwrap();

    let intent_drift = make_intent("drift");
    let drift_id = intent_drift.action_id;
    let drift_digest = intent_drift.payload_digest;
    let AuthorizationOutcome::ApprovalRequired {
        approval_scope,
        revision,
        ..
    } = broker
        .authorize_action(intent_drift, &authority)
        .await
        .unwrap()
    else {
        panic!("ApprovalRequired attendu");
    };
    let calls_after_p1 = double_ok.evaluate_call_count();

    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard-reconfigured.local:8443")),
                guard_mode: Some(GuardMode::GuardRequired),
                mapping_profile: Some(caps_ok.mapping_profile.clone()),
                ..ConfigureGuardCommand::default()
            },
            Some(double_ok.clone()),
        )
        .await
        .unwrap();

    let drift_err = broker
        .resolve_action_approval(
            &admin,
            ResolveActionApprovalCommand {
                decision_receipt_id: ReceiptId::from_u128(82_009),
                decision_command_digest: Sha256Digest::from_bytes(b"resolve-drift"),
                action_id: drift_id,
                approval_scope,
                payload_digest: drift_digest,
                decision: ApprovalDecision::Approve,
                expected_revision: revision,
                reason: String::from("should stop before network phase 2"),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        drift_err,
        ActionBrokerError::GuardUnavailable { .. }
    ));
    assert_eq!(double_ok.evaluate_call_count(), calls_after_p1);
}

#[tokio::test]
async fn t_require_approval_rejected_when_capabilities_not_negotiated() {
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(82_999));
    let dir = local_test_dir("t-rem-no-caps").unwrap();
    let root = dir.path().to_path_buf();
    let probe = Arc::new(TestIsolationProbe::standard_available());
    let fallback = Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
        "policy.local.fallback.v1",
    ]));

    let project_id = ProjectId::from_u128(83);
    let authority = compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("project"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("fs.write")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![root.clone()]),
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
    );

    let caps = remote_approval_capabilities();
    let double = Arc::new(DeterministicGuardDouble::with_capabilities(
        clock.clone(),
        caps.clone(),
    ));
    double.push_outcome(ScriptedGuardOutcome::RequireApproval {
        approval_scope: ApprovalScopeId::from_u128(82_901),
        reason: String::from("approval without negotiated caps"),
    });

    // Construit sans capacités négociées (`guard_capabilities = None`) :
    // RequireApproval DOIT être refusé fail-closed tant que supports_remote_approval n'a pas été négocié.
    let broker = ActionBroker::new_with_policy_snapshot_and_guard(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        probe,
        Arc::new(unleash_action_broker::StrictNoneAcceptedObligationChecker),
        fallback,
        BrokerConfig::for_test(test_fence()),
        Arc::new(unleash_action_broker::InMemoryBrokerJournal::default()),
        unleash_action_broker::InitialEffectivePolicy {
            project_id: Some(project_id),
            policy_revision: Revision::INITIAL,
            scope_revision: Revision::new(1),
            policy_digest: unleash_domain::Sha256Digest::from_bytes(b"policy"),
            isolation_mode: IsolationMode::Standard,
            guard_mode: GuardMode::GuardRequired,
            lineage_fence: test_fence(),
        },
        Some(double),
        caps.mapping_profile,
    )
    .unwrap();

    let intent = ActionIntent {
        action_id: ids.new_action_id(),
        subject: ActionSubject::new_control_plane(
            ActorId::new("uid:501").unwrap(),
            String::from("cmd:no-caps"),
        )
        .unwrap(),
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join("no-caps.txt"))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({"tag": "nc"}))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: TimestampMs::new(1_767_225_600_000 + 600_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    let aid = intent.action_id;
    let err = broker
        .authorize_action(intent, &authority)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ActionBrokerError::GuardApprovalUnsupported { .. }),
        "RequireApproval sans capacités négociées doit être refusé GuardApprovalUnsupported, obtenu {err:?}"
    );
    assert_eq!(broker.action_state(aid), Some(ActionState::Denied));
}
