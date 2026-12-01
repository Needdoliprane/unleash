//! T-V1-STORE-2F — Couverture TDD Wave 2F pour `unleash-store` :
//! - Automatisations réutilisables et points de contrôle de supervision (F019) ;
//! - Décisions d'étapes, contrôle de run, normalisation et simulations de workflow (F005/F006) ;
//! - Import de secrets, évaluations d'autorisation, reprise, contexte, opérations,
//!   vue d'ensemble, terminaux et processus (F017/F018/F003/F011).

use rusqlite::params;
use serde_json::json;
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, CommandId, InvocationId, ManifestId,
    MissionId, ProcessId, ProcessRunUuid, ProjectId, RequestId, Revision, RunId, RunState,
    SessionId, Sha256Digest, StepId, StepState, TerminalId, TimestampMs,
};
use unleash_protocol::ReasonCode;
use unleash_store::automations::{
    AutomationDataContent, AutomationDraftState, AutomationEvaluationState, AutomationMode,
    AutomationModePublicationSpec, AutomationModelPolicy, AutomationOriginKind,
    AutomationTargetCategory, CreateAutomationDraftRequest, DecideSupervisionCheckpointRequest,
    DeprecateAutomationVersionRequest, EvaluateAutomationDraftRequest, ImportAutomationDataRequest,
    LearnAutomationRequest, PublishAutomationVersionRequest, RecordSupervisionCheckpointRequest,
    RepairAutomationRequest, RevokeAutomationVersionRequest, SaveAutomationDraftRequest,
    SearchAutomationsQuery, SupervisionCheckpointState, SupervisionDecision,
    SupervisionObservationStatus, ValidateAutomationDataRequest, ValidateAutomationDraftRequest,
};
use unleash_store::security_recovery_ext::{
    AuthorizationEvaluationState, BeginSecretImportRequest, CompleteSecretImportRequest,
    DiscoverTerminalsQuery, GetOperationQuery, ListInvocationsQuery, ListProcessesQuery,
    OperationLineageStatus, OperationLookupKey, RecordAuthorizationEvaluationRequest,
    RecordRecoveryReportRequest, RecoveryInventoryCoverage, RecoveryReportState,
    RequestContextCompactionRequest, ResumeRecoveredInvocationRequest, SecretImportClientKind,
    SecretImportSessionState, StopProcessRequest,
};
use unleash_store::workflow_simulations::{
    AcceptStepRequest, CancelRunRequest, DraftWorkflowFromIntentRequest, ListWorkflowsQuery,
    NormalizeWorkflowDraftRequest, PauseRunRequest, RequestCorrectionRequest, ResumeRunRequest,
    SimulateWorkflowRequest, WorkflowSimulationStatus, WorkflowSimulationTarget,
};
use unleash_store::{StoreConfig, StoreError, UnleashStore, WriteCriticality};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn open_test_store(
    prefix: &str,
) -> Result<(tempfile::TempDir, UnleashStore), Box<dyn std::error::Error>> {
    let dir = local_test_dir(prefix)?;
    let store = UnleashStore::open(StoreConfig::new(dir.path().join("store")))?;
    store.initialize_daemon_principals()?;
    Ok((dir, store))
}

fn sha_fill(hex_digit: char) -> Result<Sha256Digest, Box<dyn std::error::Error>> {
    let hex: String = std::iter::repeat_n(hex_digit, 64).collect();
    Ok(format!("sha256:{hex}").parse()?)
}

fn seed_live_object(
    store: &UnleashStore,
    hash: Sha256Digest,
    relpath: &str,
    byte_length: i64,
) -> TestResult {
    let rel = relpath.to_owned();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT OR IGNORE INTO object_records
             (object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms)
             VALUES (?1, 1, ?2, ?3, 'application/json', 'live', ?4)",
            params![hash.as_prefixed_str(), rel, byte_length, now.as_i64()],
        )?;
        Ok(())
    })?;
    Ok(())
}

struct CoreFixture {
    project_id: ProjectId,
    mission_id: MissionId,
    agent_id: AgentId,
    session_id: SessionId,
    manifest_id: ManifestId,
    run_id: RunId,
    eval_run_id: RunId,
    step_id: StepId,
    eval_step_id: StepId,
    invocation_id: InvocationId,
    action_id: ActionId,
    process_id: ProcessId,
    process_run_uuid: ProcessRunUuid,
    terminal_id: TerminalId,
    principal_id: String,
    actor_id: ActorId,
    workflow_version_id: String,
    qual_workflow_version_id: String,
    source_binding_id: String,
    discovery_receipt_id: String,
    bundle_hash: Sha256Digest,
    obj_hash_1: Sha256Digest,
    obj_hash_2: Sha256Digest,
    authority: AuthorityGeneration,
}

#[expect(
    clippy::too_many_lines,
    reason = "Fixture complète multi-tables V1 (projets, agents, runs, processus, terminaux, sources)"
)]
fn seed_core_fixture(store: &UnleashStore) -> Result<CoreFixture, Box<dyn std::error::Error>> {
    let daemon = store.daemon_state()?;
    let project_id = ProjectId::from_uuid(Uuid::from_u128(0x0100));
    let mission_id = MissionId::from_uuid(Uuid::from_u128(0x0200));
    let agent_id = AgentId::from_uuid(Uuid::from_u128(0x0300));
    let session_id = SessionId::from_uuid(Uuid::from_u128(0x0400));
    let manifest_id = ManifestId::from_uuid(Uuid::from_u128(0x0500));
    let run_id = RunId::from_uuid(Uuid::from_u128(0x0600));
    let eval_run_id = RunId::from_uuid(Uuid::from_u128(0x0601));
    let step_id = StepId::from_uuid(Uuid::from_u128(0x0700));
    let eval_step_id = StepId::from_uuid(Uuid::from_u128(0x0701));
    let invocation_id = InvocationId::from_uuid(Uuid::from_u128(0x0800));
    let action_id = ActionId::from_uuid(Uuid::from_u128(0x0900));
    let process_id = ProcessId::from_uuid(Uuid::from_u128(0x0A00));
    let process_run_uuid = ProcessRunUuid::from_uuid(Uuid::from_u128(0x0A01));
    let terminal_id = TerminalId::from_uuid(Uuid::from_u128(0x0B00));
    let principal_id = "principal:operator-1".to_owned();
    let actor_id = ActorId::new("uid:1000")?;
    let workflow_version_id = "wf-v1".to_owned();
    let qual_workflow_version_id = "wf-qual-v1".to_owned();
    let source_binding_id = "sb-csv-1".to_owned();
    let discovery_receipt_id = "disc-rcpt-1".to_owned();
    let bundle_hash = sha_fill('a')?;
    let obj_hash_1 = sha_fill('1')?;
    let obj_hash_2 = sha_fill('2')?;

    store.register_principal(&principal_id, "user", actor_id.as_str())?;
    store.register_principal("principal:system-obs", "system", "system:observer")?;
    seed_live_object(store, obj_hash_1, "objects/11/seed1", 128)?;
    seed_live_object(store, obj_hash_2, "objects/22/seed2", 256)?;
    seed_live_object(store, bundle_hash, "objects/aa/bundle", 64)?;

    let p_id = project_id.to_string();
    let m_id = mission_id.to_string();
    let a_id = agent_id.to_string();
    let s_id = session_id.to_string();
    let man_id = manifest_id.to_string();
    let r_id = run_id.to_string();
    let er_id = eval_run_id.to_string();
    let step_str = step_id.to_string();
    let est_id = eval_step_id.to_string();
    let inv_id = invocation_id.to_string();
    let act_id = action_id.to_string();
    let proc_id = process_id.to_string();
    let proc_run = process_run_uuid.to_string();
    let term_id = terminal_id.to_string();
    let princ = principal_id.clone();
    let act_str = actor_id.as_str().to_owned();
    let wf_id = workflow_version_id.clone();
    let qwf_id = qual_workflow_version_id.clone();
    let binding_str = source_binding_id.clone();
    let disc_id = discovery_receipt_id.clone();
    let auth_str = daemon.authority_generation.to_string();
    let stream_str = daemon.stream_id.to_string();

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let now_i64 = now.as_i64();
        tx.execute(
            "INSERT INTO projects (project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
             VALUES (?1, 'Projet 2F', 5, 'active', 1, ?2, ?2)",
            params![p_id, now_i64],
        )?;
        tx.execute(
            "INSERT INTO agents (agent_id, level, project_id, state, revision)
             VALUES (?1, 'N', ?2, 'active', 1)",
            params![a_id, p_id],
        )?;
        tx.execute(
            "INSERT INTO sessions (session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
             VALUES (?1, ?2, ?3, 1, 'open', ?4)",
            params![s_id, a_id, man_id, now_i64],
        )?;
        tx.execute(
            "INSERT INTO context_manifests
             (manifest_id, session_id, parent_manifest_id, base_session_revision, content_hash, schema_version, created_at_ms)
             VALUES (?1, ?2, NULL, 1, ?3, 1, ?4)",
            params![man_id, s_id, obj_hash_1.as_prefixed_str(), now_i64],
        )?;
        tx.execute(
            "INSERT INTO missions
             (mission_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
             VALUES (?1, ?2, 'user', ?3, 'human', 'active', 1)",
            params![m_id, p_id, princ],
        )?;
        tx.execute(
            "INSERT INTO workflow_versions
             (workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
             VALUES (?1, 1, 'published', ?3, ?4, ?5),
                    (?2, 1, 'qualification_only', ?3, ?4, ?5)",
            params![wf_id, qwf_id, obj_hash_1.as_prefixed_str(), now_i64, p_id],
        )?;
        tx.execute(
            "INSERT INTO effective_bundles
             (bundle_hash, schema_version, role_version_id, workflow_version_id, requested_model_profile_version_id,
              allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
             VALUES (?1, 1, 'role:v1', ?2, 'profile:v1', ?3, ?4, 'scope:1', 1, ?3)",
            params![
                bundle_hash.as_prefixed_str(),
                wf_id,
                obj_hash_1.as_prefixed_str(),
                man_id
            ],
        )?;
        tx.execute(
            "INSERT INTO workflow_runs
             (run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash,
              state, revision, started_at_ms)
             VALUES (?1, ?3, ?4, 'operational', 'run nominal', ?6, 'running', 1, ?7),
                    (?2, ?3, ?5, 'evaluation', 'run qualification', ?6, 'running', 1, ?7)",
            params![
                r_id,
                er_id,
                m_id,
                wf_id,
                qwf_id,
                bundle_hash.as_prefixed_str(),
                now_i64
            ],
        )?;
        tx.execute(
            "INSERT INTO step_instances
             (step_id, run_id, definition_node_id, iteration_vector, step_attempt, state, revision)
             VALUES (?1, ?3, 'node-1', '[]', 1, 'awaiting_decision', 1),
                    (?2, ?4, 'node-eval-1', '[]', 1, 'running', 1)",
            params![step_str, est_id, r_id, er_id],
        )?;
        tx.execute(
            "INSERT INTO events
             (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
              event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
              payload_json, payload_state, payload_hash, sensitivity, causation_kind, causation_id, correlation_id)
             VALUES ('evt-seed-1', ?1, 'workflow_run', ?2, 1, 0, 'RunStarted', 1, ?3, ?4, ?4, ?5, ?5,
                     '{}', 'full', ?6, 'project', 'external', 'seed', ?2)",
            params![
                stream_str,
                r_id,
                p_id,
                act_str,
                now_i64,
                obj_hash_1.as_prefixed_str()
            ],
        )?;
        tx.execute(
            "INSERT INTO registry_bindings (run_id, slot_id, bound_versions_hash, bound_event_id, state)
             VALUES (?1, 'slot-dev', ?2, 'evt-seed-1', 'bound')",
            params![r_id, obj_hash_1.as_prefixed_str()],
        )?;
        tx.execute(
            "INSERT INTO invocations
             (invocation_id, agent_id, session_id, trigger_event_id, run_id, step_id, effective_bundle_hash,
              context_manifest_id, state, wait_reason, admission_class, revision, created_at_ms)
             VALUES (?1, ?2, ?3, 'evt-seed-1', ?4, ?5, ?6, ?7, 'reconciling', NULL, 'work', 1, ?8)",
            params![
                inv_id,
                a_id,
                s_id,
                r_id,
                step_str,
                bundle_hash.as_prefixed_str(),
                man_id,
                now_i64
            ],
        )?;
        tx.execute(
            "INSERT INTO actions
             (action_id, origin_kind, control_principal_id, run_id, step_id, action_type, payload_hash,
              policy_revision, authority_generation, daemon_epoch, fence, state, reconcile_strategy,
              revision, created_at_ms, project_id, updated_at_ms)
             VALUES (?1, 'control_plane', ?2, ?3, ?4, 'process.launch', ?5, 1, ?6, 1, 1, 'in_flight',
                     'observe_then_decide', 1, ?7, ?8, ?7)",
            params![
                act_id,
                princ,
                r_id,
                step_str,
                obj_hash_1.as_prefixed_str(),
                auth_str,
                now_i64,
                p_id
            ],
        )?;
        tx.execute(
            "INSERT INTO resource_fences (authority_generation, resource_kind, resource_key, last_fence)
             VALUES (?1, 'terminal', ?2, 1)",
            params![auth_str, term_id],
        )?;
        tx.execute(
            "INSERT INTO resource_leases
             (lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
              daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state)
             VALUES ('lease-term-1', ?1, 'terminal', ?2, 'principal', ?3, 1, 1, 'boot-1', 60000, 1, ?4, 'held')",
            params![auth_str, term_id, princ, now_i64 + 60_000],
        )?;
        tx.execute(
            "INSERT INTO processes
             (process_id, action_id, process_run_uuid, authority_generation, host_id, pid, pgid,
              boot_identity, start_identity, identity_backend, owner_uid, cwd_ref, state, last_observed_at_ms)
             VALUES (?1, ?2, ?3, ?4, 'host-1', 4242, 4242, 'boot-1', 'start-1', 'procfs', 1000, 'cwd:root', 'live', ?5)",
            params![proc_id, act_id, proc_run, auth_str, now_i64],
        )?;
        tx.execute(
            "INSERT INTO terminal_sessions
             (terminal_id, process_id, owner_agent_id, mission_id, purpose_key, rows, cols,
              lease_id, input_seq, durable_log_seq, state, control_revision)
             VALUES (?1, ?2, ?3, ?4, 'test-runner', 30, 100, 'lease-term-1', 0, 0, 'ready', 1)",
            params![term_id, proc_id, a_id, m_id],
        )?;
        tx.execute(
            "INSERT INTO source_bindings (source_binding_id, project_id, kind, target_ref, state, revision, created_at_ms)
             VALUES (?1, ?2, 'project_file', 'data/invoices.csv', 'active', 1, ?3)",
            params![binding_str, p_id, now_i64],
        )?;
        tx.execute(
            "INSERT INTO discovery_receipts (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
             VALUES (?1, ?2, 'create_new', ?3, ?4)",
            params![disc_id, auth_str, obj_hash_1.as_prefixed_str(), now_i64],
        )?;
        Ok(())
    })?;

    Ok(CoreFixture {
        project_id,
        mission_id,
        agent_id,
        session_id,
        manifest_id,
        run_id,
        eval_run_id,
        step_id,
        eval_step_id,
        invocation_id,
        action_id,
        process_id,
        process_run_uuid,
        terminal_id,
        principal_id,
        actor_id,
        workflow_version_id,
        qual_workflow_version_id,
        source_binding_id,
        discovery_receipt_id,
        bundle_hash,
        obj_hash_1,
        obj_hash_2,
        authority: daemon.authority_generation,
    })
}

fn cmd_id(n: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0xF000_0000 + n))
}

fn req_id(n: u128) -> RequestId {
    RequestId::from_uuid(Uuid::from_u128(0xE000_0000 + n))
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet bout-en-bout F019 du brouillon à la révocation"
)]
fn t_f019_automations_full_lifecycle_and_invariants() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-f019-lifecycle")?;
    let fx = seed_core_fixture(&store)?;

    // 1. CreateAutomationDraft + idempotent replay + GetAutomationDraft
    let create_req = CreateAutomationDraftRequest {
        command_id: cmd_id(1),
        request_id: req_id(1),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        project_id: fx.project_id,
        entry_id: "invoice-reconcile".to_owned(),
        origin_kind: AutomationOriginKind::Manual,
        source_automation_version_id: None,
        source_run_id: None,
        discovery_receipt_id: Some(fx.discovery_receipt_id.clone()),
        design_invocation_id: None,
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned(), "supervised".to_owned()],
        created_by_principal_id: fx.principal_id.clone(),
    };
    let created = store.create_automation_draft(create_req.clone())?;
    assert!(!created.replayed);
    assert_eq!(created.draft.revision, Revision::new(1));
    assert_eq!(created.draft.state, AutomationDraftState::Draft);

    let replayed = store.create_automation_draft(create_req)?;
    assert!(replayed.replayed);
    assert_eq!(replayed.receipt.receipt_id, created.receipt.receipt_id);

    let fetched = store.get_automation_draft("ad-invoice-1")?;
    assert_eq!(fetched.value.entry_id, "invoice-reconcile");
    assert_eq!(fetched.value.origin_kind, AutomationOriginKind::Manual);

    // 2. SaveAutomationDraft (stale revision fails, current revision succeeds)
    let stale_save = store.save_automation_draft(SaveAutomationDraftRequest {
        command_id: cmd_id(2),
        request_id: req_id(2),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_revision: Revision::new(99),
        content_hash: fx.obj_hash_2,
        supported_modes: vec!["replay".to_owned(), "supervised".to_owned()],
    });
    assert!(matches!(
        stale_save,
        Err(StoreError::RevisionConflict { .. })
    ));

    let saved = store.save_automation_draft(SaveAutomationDraftRequest {
        command_id: cmd_id(3),
        request_id: req_id(3),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_revision: Revision::new(1),
        content_hash: fx.obj_hash_2,
        supported_modes: vec!["replay".to_owned(), "supervised".to_owned()],
    })?;
    assert_eq!(saved.draft.revision, Revision::new(2));
    assert_eq!(saved.draft.content_hash, fx.obj_hash_2);

    // 3. LearnAutomation -> origin_kind = 'learn'
    let learned = store.learn_automation(LearnAutomationRequest {
        command_id: cmd_id(4),
        request_id: req_id(4),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-learn-1".to_owned(),
        project_id: fx.project_id,
        entry_id: "invoice-reconcile".to_owned(),
        source_run_id: Some(fx.run_id),
        discovery_receipt_id: Some(fx.discovery_receipt_id.clone()),
        design_invocation_id: Some(fx.invocation_id),
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
        created_by_principal_id: fx.principal_id.clone(),
    })?;
    assert_eq!(learned.draft.origin_kind, AutomationOriginKind::Learn);

    // 4. Unvalidated draft cannot be published
    let unvalidated_pub = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(5),
        request_id: req_id(5),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(2),
        automation_version_id: "auto-ver-1".to_owned(),
        registry_version_id: "reg-ver-1".to_owned(),
        scope_kind: "project".to_owned(),
        scope_owner_key: fx.project_id.to_string(),
        expected_previous_version: 0,
        parameter_schema_hash: fx.obj_hash_1,
        author_principal_id: fx.principal_id.clone(),
        discovery_receipt_id: fx.discovery_receipt_id.clone(),
        modes: vec![AutomationModePublicationSpec {
            automation_mode: "replay".to_owned(),
            workflow_version_id: fx.workflow_version_id.clone(),
            model_policy: "forbidden".to_owned(),
            driver_manifest_hash: fx.obj_hash_1,
            contract_manifest_hash: fx.obj_hash_2,
        }],
    });
    assert!(matches!(
        unvalidated_pub,
        Err(StoreError::ContractViolation { .. })
    ));

    // 5. ValidateAutomationDraft -> inserts evaluation_reports & binds validation_report_id
    let validated = store.validate_automation_draft(ValidateAutomationDraftRequest {
        command_id: cmd_id(6),
        request_id: req_id(6),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(2),
        evaluation_report_id: "eval-rep-draft-1".to_owned(),
        required_checks: json!(["schema", "bindings", "bounds"]),
        judge_policy: "deterministic.v1".to_owned(),
        result: "passed".to_owned(),
        passed: true,
        report_content_hash: fx.obj_hash_2,
    })?;
    assert_eq!(validated.draft.state, AutomationDraftState::Validated);
    assert_eq!(
        validated.draft.validation_report_id.as_deref(),
        Some("eval-rep-draft-1")
    );
    assert_eq!(validated.draft.revision, Revision::new(3));

    // 6. EvaluateAutomationDraft (negative: replay with model_dispatch_count > 0 refused)
    let bad_eval = store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(7),
        request_id: req_id(7),
        actor_id: fx.actor_id.clone(),
        evaluation_id: "aeval-bad-1".to_owned(),
        draft_id: "ad-invoice-1".to_owned(),
        draft_revision: Revision::new(3),
        candidate_content_hash: fx.obj_hash_2,
        qualification_workflow_version_id: fx.qual_workflow_version_id.clone(),
        evaluation_run_id: fx.eval_run_id,
        data_revision_id: None,
        automation_mode: AutomationMode::Replay,
        model_policy: AutomationModelPolicy::Forbidden,
        target_category: AutomationTargetCategory::Fixture,
        target_ref: "fixture://invoices-v1".to_owned(),
        evaluation_report_id: Some("eval-rep-draft-1".to_owned()),
        model_dispatch_count: 1,
        model_denied_attempt_count: 0,
        state: AutomationEvaluationState::Passed,
        limitations: vec![],
        completed_at_ms: None,
    });
    assert!(matches!(
        bad_eval,
        Err(StoreError::ContractViolation {
            reason: Some(
                ReasonCode::ModelCallsForbidden | ReasonCode::AutomationModePolicyMismatch
            ),
            ..
        })
    ));

    // Valid evaluation in replay mode with 0 dispatches and 2 denied attempts recorded
    let evaluated = store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(8),
        request_id: req_id(8),
        actor_id: fx.actor_id.clone(),
        evaluation_id: "aeval-1".to_owned(),
        draft_id: "ad-invoice-1".to_owned(),
        draft_revision: Revision::new(3),
        candidate_content_hash: fx.obj_hash_2,
        qualification_workflow_version_id: fx.qual_workflow_version_id.clone(),
        evaluation_run_id: fx.eval_run_id,
        data_revision_id: None,
        automation_mode: AutomationMode::Replay,
        model_policy: AutomationModelPolicy::Forbidden,
        target_category: AutomationTargetCategory::Fixture,
        target_ref: "fixture://invoices-v1".to_owned(),
        evaluation_report_id: Some("eval-rep-draft-1".to_owned()),
        model_dispatch_count: 0,
        model_denied_attempt_count: 2,
        state: AutomationEvaluationState::Passed,
        limitations: vec!["fixture_only".to_owned()],
        completed_at_ms: None,
    })?;
    assert_eq!(evaluated.evaluation.model_dispatch_count, 0);
    assert_eq!(evaluated.evaluation.model_denied_attempt_count, 2);

    let got_eval = store.get_automation_evaluation("aeval-1")?;
    assert_eq!(got_eval.value.state, AutomationEvaluationState::Passed);
    assert_eq!(got_eval.value.model_denied_attempt_count, 2);

    // 7. PublishAutomationVersion refuses non-publishable mode (`learn`)
    let bad_mode_pub = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(9),
        request_id: req_id(9),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(3),
        automation_version_id: "auto-ver-bad".to_owned(),
        registry_version_id: "reg-ver-bad".to_owned(),
        scope_kind: "project".to_owned(),
        scope_owner_key: fx.project_id.to_string(),
        expected_previous_version: 0,
        parameter_schema_hash: fx.obj_hash_1,
        author_principal_id: fx.principal_id.clone(),
        discovery_receipt_id: fx.discovery_receipt_id.clone(),
        modes: vec![AutomationModePublicationSpec {
            automation_mode: "learn".to_owned(),
            workflow_version_id: fx.workflow_version_id.clone(),
            model_policy: "allowed_bounded".to_owned(),
            driver_manifest_hash: fx.obj_hash_1,
            contract_manifest_hash: fx.obj_hash_2,
        }],
    });
    assert!(matches!(
        bad_mode_pub,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationModePolicyMismatch),
            ..
        })
    ));

    // Valid publication with replay + supervised
    let published = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(10),
        request_id: req_id(10),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(3),
        automation_version_id: "auto-ver-1".to_owned(),
        registry_version_id: "reg-ver-1".to_owned(),
        scope_kind: "project".to_owned(),
        scope_owner_key: fx.project_id.to_string(),
        expected_previous_version: 0,
        parameter_schema_hash: fx.obj_hash_1,
        author_principal_id: fx.principal_id.clone(),
        discovery_receipt_id: fx.discovery_receipt_id.clone(),
        modes: vec![
            AutomationModePublicationSpec {
                automation_mode: "replay".to_owned(),
                workflow_version_id: fx.workflow_version_id.clone(),
                model_policy: "forbidden".to_owned(),
                driver_manifest_hash: fx.obj_hash_1,
                contract_manifest_hash: fx.obj_hash_2,
            },
            AutomationModePublicationSpec {
                automation_mode: "supervised".to_owned(),
                workflow_version_id: fx.workflow_version_id.clone(),
                model_policy: "allowed_bounded".to_owned(),
                driver_manifest_hash: fx.obj_hash_2,
                contract_manifest_hash: fx.obj_hash_2,
            },
        ],
    })?;
    assert_eq!(published.version.modes.len(), 2);
    assert_eq!(published.version.publication_state, "published");

    // GetAutomationVersion + SearchAutomations
    let got_ver = store.get_automation_version("auto-ver-1")?;
    assert_eq!(got_ver.value.version, 1);
    assert_eq!(got_ver.value.modes.len(), 2);

    let search = store.search_automations(SearchAutomationsQuery {
        scope_kind: Some("project".to_owned()),
        scope_owner_key: Some(fx.project_id.to_string()),
        mode: Some(AutomationMode::Replay),
        publication_state: Some("published".to_owned()),
        text_query: Some("invoice".to_owned()),
        limit: Some(10),
    })?;
    assert_eq!(search.value.len(), 1);
    assert_eq!(
        search
            .value
            .first()
            .map(|s| s.automation_version_id.as_str()),
        Some("auto-ver-1")
    );

    // Published draft cannot be mutated
    let mutate_published_draft = store.save_automation_draft(SaveAutomationDraftRequest {
        command_id: cmd_id(11),
        request_id: req_id(11),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-invoice-1".to_owned(),
        expected_revision: Revision::new(4),
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
    });
    assert!(matches!(
        mutate_published_draft,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    // 8. RepairAutomation creates a new draft (`origin_kind = 'repair'`) without mutating published version
    let repaired = store.repair_automation(RepairAutomationRequest {
        command_id: cmd_id(12),
        request_id: req_id(12),
        actor_id: fx.actor_id.clone(),
        draft_id: "ad-repair-1".to_owned(),
        project_id: fx.project_id,
        entry_id: "invoice-reconcile".to_owned(),
        source_automation_version_id: "auto-ver-1".to_owned(),
        source_run_id: Some(fx.run_id),
        design_invocation_id: Some(fx.invocation_id),
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
        created_by_principal_id: fx.principal_id.clone(),
    })?;
    assert_eq!(repaired.draft.origin_kind, AutomationOriginKind::Repair);
    assert_eq!(
        repaired.draft.source_automation_version_id.as_deref(),
        Some("auto-ver-1")
    );
    let ver_after_repair = store.get_automation_version("auto-ver-1")?;
    assert_eq!(ver_after_repair.value.content_hash, fx.obj_hash_2);
    assert_eq!(ver_after_repair.value.publication_state, "published");

    // 9. DeprecateAutomationVersion -> RevokeAutomationVersion -> deprecate after revoke refused
    let dep = store.deprecate_automation_version(DeprecateAutomationVersionRequest {
        command_id: cmd_id(13),
        request_id: req_id(13),
        actor_id: fx.actor_id.clone(),
        automation_version_id: "auto-ver-1".to_owned(),
        expected_registry_revision: Revision::new(1),
        reason: "remplacée par v2".to_owned(),
    })?;
    assert_eq!(dep.publication_state, "deprecated");
    assert_eq!(dep.registry_revision, Revision::new(2));

    let rev = store.revoke_automation_version(RevokeAutomationVersionRequest {
        command_id: cmd_id(14),
        request_id: req_id(14),
        actor_id: fx.actor_id.clone(),
        automation_version_id: "auto-ver-1".to_owned(),
        expected_registry_revision: Revision::new(2),
        reason: "faille de sélecteur DOM".to_owned(),
    })?;
    assert_eq!(rev.publication_state, "revoked");
    assert_eq!(rev.registry_revision, Revision::new(3));

    let dep_after_rev = store.deprecate_automation_version(DeprecateAutomationVersionRequest {
        command_id: cmd_id(15),
        request_id: req_id(15),
        actor_id: fx.actor_id,
        automation_version_id: "auto-ver-1".to_owned(),
        expected_registry_revision: Revision::new(3),
        reason: "tentative de rétrogradation".to_owned(),
    });
    assert!(matches!(
        dep_after_rev,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet révisions de données immuables et points de contrôle de supervision"
)]
fn t_f019_automation_data_revisions_and_supervision_checkpoints() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-f019-data-cp")?;
    let fx = seed_core_fixture(&store)?;

    // ImportAutomationData with CAS RawBytes -> object_records live + immutable revision
    let imported = store.import_automation_data(ImportAutomationDataRequest {
        command_id: cmd_id(20),
        request_id: req_id(20),
        actor_id: fx.actor_id.clone(),
        data_revision_id: "data-rev-1".to_owned(),
        source_binding_id: fx.source_binding_id.clone(),
        parent_data_revision_id: None,
        correction_provenance_ref: None,
        schema_hash: fx.obj_hash_1,
        parser_profile_hash: fx.obj_hash_2,
        content: AutomationDataContent::RawBytes {
            bytes: b"id,amount\n1,100\n2,200\n".to_vec(),
            media_type: "text/csv".to_owned(),
        },
        row_count: 2,
    })?;
    assert_eq!(imported.revision.row_count, 2);
    assert!(imported.revision.validation_report_id.is_none());

    // ValidateAutomationData attaches validation_report_id ONCE
    let val_data = store.validate_automation_data(ValidateAutomationDataRequest {
        command_id: cmd_id(21),
        request_id: req_id(21),
        actor_id: fx.actor_id.clone(),
        data_revision_id: "data-rev-1".to_owned(),
        evaluation_report_id: "eval-rep-data-1".to_owned(),
        required_checks: json!(["csv_schema", "row_limits"]),
        judge_policy: "deterministic.v1".to_owned(),
        result: "valid".to_owned(),
        report_content_hash: fx.obj_hash_1,
    })?;
    assert_eq!(
        val_data.revision.validation_report_id.as_deref(),
        Some("eval-rep-data-1")
    );

    // Second ValidateAutomationData on same revision MUST fail (already attached)
    let second_val = store.validate_automation_data(ValidateAutomationDataRequest {
        command_id: cmd_id(22),
        request_id: req_id(22),
        actor_id: fx.actor_id.clone(),
        data_revision_id: "data-rev-1".to_owned(),
        evaluation_report_id: "eval-rep-data-2".to_owned(),
        required_checks: json!(["csv_schema"]),
        judge_policy: "deterministic.v1".to_owned(),
        result: "valid".to_owned(),
        report_content_hash: fx.obj_hash_2,
    });
    assert!(matches!(
        second_val,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    // Correction revision references parent_data_revision_id
    let corrected = store.import_automation_data(ImportAutomationDataRequest {
        command_id: cmd_id(23),
        request_id: req_id(23),
        actor_id: fx.actor_id.clone(),
        data_revision_id: "data-rev-2".to_owned(),
        source_binding_id: fx.source_binding_id,
        parent_data_revision_id: Some("data-rev-1".to_owned()),
        correction_provenance_ref: Some("correction:operator-1".to_owned()),
        schema_hash: fx.obj_hash_1,
        parser_profile_hash: fx.obj_hash_2,
        content: AutomationDataContent::ExistingLiveObject {
            content_hash: fx.obj_hash_2,
        },
        row_count: 2,
    })?;
    assert_eq!(
        corrected.revision.parent_data_revision_id.as_deref(),
        Some("data-rev-1")
    );
    let read_rev = store.get_automation_data_revision("data-rev-2")?;
    assert_eq!(
        read_rev.value.correction_provenance_ref.as_deref(),
        Some("correction:operator-1")
    );

    // Supervision checkpoints: unknown + safe_to_continue=true MUST fail
    let bad_cp = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(24),
        request_id: req_id(24),
        actor_id: fx.actor_id.clone(),
        checkpoint_id: "cp-bad-1".to_owned(),
        run_id: fx.run_id,
        step_id: fx.step_id,
        checkpoint_name: "after-submit".to_owned(),
        ordinal: 1,
        observation_status: SupervisionObservationStatus::Unknown,
        safe_to_continue: true,
        effect_state: "outcome_unknown".to_owned(),
        observation_evidence_id: None,
        supervisor_invocation_id: Some(fx.invocation_id),
    });
    assert!(matches!(bad_cp, Err(StoreError::ContractViolation { .. })));

    // Operational run checkpoint with unknown + safe_to_continue=false
    let op_cp = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(25),
        request_id: req_id(25),
        actor_id: fx.actor_id.clone(),
        checkpoint_id: "cp-op-1".to_owned(),
        run_id: fx.run_id,
        step_id: fx.step_id,
        checkpoint_name: "after-submit".to_owned(),
        ordinal: 1,
        observation_status: SupervisionObservationStatus::Unknown,
        safe_to_continue: false,
        effect_state: "outcome_unknown".to_owned(),
        observation_evidence_id: None,
        supervisor_invocation_id: Some(fx.invocation_id),
    })?;
    assert_eq!(op_cp.checkpoint.state, SupervisionCheckpointState::Open);

    // Cannot decide `continue` when safe_to_continue = false
    let bad_decide = store.decide_supervision_checkpoint(DecideSupervisionCheckpointRequest {
        command_id: cmd_id(26),
        request_id: req_id(26),
        actor_id: fx.actor_id.clone(),
        checkpoint_id: "cp-op-1".to_owned(),
        expected_revision: Revision::new(1),
        decision: SupervisionDecision::Continue,
        decision_reason: "forçage interdit".to_owned(),
        decision_evidence_bundle_id: None,
        supervisor_invocation_id: Some(fx.invocation_id),
    });
    assert!(matches!(
        bad_decide,
        Err(StoreError::ContractViolation { .. })
    ));

    // Escalate on unknown succeeds -> blocked
    let escalated = store.decide_supervision_checkpoint(DecideSupervisionCheckpointRequest {
        command_id: cmd_id(27),
        request_id: req_id(27),
        actor_id: fx.actor_id.clone(),
        checkpoint_id: "cp-op-1".to_owned(),
        expected_revision: Revision::new(1),
        decision: SupervisionDecision::Escalate,
        decision_reason: "réconciliation humaine requise".to_owned(),
        decision_evidence_bundle_id: Some("bundle-esc-1".to_owned()),
        supervisor_invocation_id: Some(fx.invocation_id),
    })?;
    assert_eq!(
        escalated.checkpoint.state,
        SupervisionCheckpointState::Blocked
    );

    // Evaluation run checkpoint (purpose='evaluation') with observed + safe_to_continue=true -> Continue
    let eval_cp = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(28),
        request_id: req_id(28),
        actor_id: fx.actor_id.clone(),
        checkpoint_id: "cp-eval-1".to_owned(),
        run_id: fx.eval_run_id,
        step_id: fx.eval_step_id,
        checkpoint_name: "eval-check".to_owned(),
        ordinal: 1,
        observation_status: SupervisionObservationStatus::Observed,
        safe_to_continue: true,
        effect_state: "observed_success".to_owned(),
        observation_evidence_id: None,
        supervisor_invocation_id: Some(fx.invocation_id),
    })?;
    assert_eq!(eval_cp.checkpoint.run_id, fx.eval_run_id);

    let eval_decided = store.decide_supervision_checkpoint(DecideSupervisionCheckpointRequest {
        command_id: cmd_id(29),
        request_id: req_id(29),
        actor_id: fx.actor_id,
        checkpoint_id: "cp-eval-1".to_owned(),
        expected_revision: Revision::new(1),
        decision: SupervisionDecision::Continue,
        decision_reason: "oracle conforme".to_owned(),
        decision_evidence_bundle_id: Some("bundle-eval-1".to_owned()),
        supervisor_invocation_id: Some(fx.invocation_id),
    })?;
    assert_eq!(
        eval_decided.checkpoint.state,
        SupervisionCheckpointState::Decided
    );

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet F005/F006 : décisions d'étape, contrôle de run, normalisation et simulations"
)]
fn t_f005_f006_decisions_run_control_drafts_and_simulations() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-f005-f006")?;
    let fx = seed_core_fixture(&store)?;

    // 1. AcceptStep -> domain_decisions + advances step awaiting_decision -> running
    let accepted = store.accept_step(AcceptStepRequest {
        command_id: cmd_id(30),
        request_id: req_id(30),
        actor_id: fx.actor_id.clone(),
        decision_id: "dec-accept-1".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: Some(0),
        evidence_bundle_id: Some("ev-bundle-1".to_owned()),
        reason: "sortie vérifiée".to_owned(),
        payload: json!({"note": "ok"}),
        advance_to: Some(StepState::Running),
    })?;
    assert_eq!(accepted.decision.decision_kind, "accept_step");
    assert_eq!(accepted.step_state, StepState::Running);
    assert_eq!(accepted.step_revision, Revision::new(2));

    // Idempotent replay of AcceptStep
    let accepted_replay = store.accept_step(AcceptStepRequest {
        command_id: cmd_id(30),
        request_id: req_id(30),
        actor_id: fx.actor_id.clone(),
        decision_id: "dec-accept-1".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: Some(0),
        evidence_bundle_id: Some("ev-bundle-1".to_owned()),
        reason: "sortie vérifiée".to_owned(),
        payload: json!({"note": "ok"}),
        advance_to: Some(StepState::Running),
    })?;
    assert!(accepted_replay.replayed);

    // 2. RequestCorrection -> domain_decisions + step -> blocked
    let corr = store.request_correction(RequestCorrectionRequest {
        command_id: cmd_id(31),
        request_id: req_id(31),
        actor_id: fx.actor_id.clone(),
        decision_id: "dec-corr-1".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(2),
        decided_by_principal_id: fx.principal_id,
        owner_epoch: Some(0),
        evidence_bundle_id: None,
        reason: "corriger le format".to_owned(),
        payload: json!({"field": "total"}),
    })?;
    assert_eq!(corr.decision.decision_kind, "request_correction");
    assert_eq!(corr.step_state, StepState::Blocked);
    assert_eq!(corr.step_revision, Revision::new(3));

    // 3. PauseRun -> ResumeRun -> CancelRun (strict transitions + RevisionConflict)
    let stale_pause = store.pause_run(PauseRunRequest {
        command_id: cmd_id(32),
        request_id: req_id(32),
        actor_id: fx.actor_id.clone(),
        run_id: fx.run_id,
        expected_revision: Revision::new(99),
        activities_reconciled: true,
        reason: "pause test".to_owned(),
    });
    assert!(matches!(
        stale_pause,
        Err(StoreError::RevisionConflict { .. })
    ));

    let paused = store.pause_run(PauseRunRequest {
        command_id: cmd_id(33),
        request_id: req_id(33),
        actor_id: fx.actor_id.clone(),
        run_id: fx.run_id,
        expected_revision: Revision::new(1),
        activities_reconciled: true,
        reason: "maintenance".to_owned(),
    })?;
    assert_eq!(paused.state, RunState::Paused);
    assert_eq!(paused.revision, Revision::new(2));

    let resumed = store.resume_run(ResumeRunRequest {
        command_id: cmd_id(34),
        request_id: req_id(34),
        actor_id: fx.actor_id.clone(),
        run_id: fx.run_id,
        expected_revision: Revision::new(2),
        reason: "reprise".to_owned(),
    })?;
    assert_eq!(resumed.state, RunState::Running);
    assert_eq!(resumed.revision, Revision::new(3));

    let cancelled = store.cancel_run(CancelRunRequest {
        command_id: cmd_id(35),
        request_id: req_id(35),
        actor_id: fx.actor_id.clone(),
        run_id: fx.run_id,
        expected_revision: Revision::new(3),
        reconcile_immediately: false,
        reason: "annulation opérateur".to_owned(),
    })?;
    assert_eq!(cancelled.state, RunState::Cancelling);
    assert_eq!(cancelled.revision, Revision::new(4));
    assert_eq!(
        cancelled.pending_reconciliation_action_ids,
        vec![fx.action_id]
    );

    // 4. GetBinding + GetWorkflowVersion + ListWorkflows
    let binding = store.get_binding(fx.run_id, "slot-dev")?;
    assert_eq!(binding.value.state, "bound");

    let wf_ver = store.get_workflow_version(&fx.workflow_version_id)?;
    assert_eq!(wf_ver.value.visibility, "published");

    let wf_list = store.list_workflows(ListWorkflowsQuery {
        project_id: Some(fx.project_id),
        visibility: Some("published".to_owned()),
        limit: Some(10),
    })?;
    assert_eq!(wf_list.value.len(), 1);

    // 5. DraftWorkflowFromIntent + NormalizeWorkflowDraft
    let raw_json = r#"{ "z": 1,   "a": [3, 2, 1] }"#;
    let draft_commit = store.draft_workflow_from_intent(DraftWorkflowFromIntentRequest {
        command_id: cmd_id(36),
        request_id: req_id(36),
        actor_id: fx.actor_id.clone(),
        draft_id: "wf-draft-intent-1".to_owned(),
        project_id: fx.project_id,
        intent_text: "Exécuter tests puis publier rapport".to_owned(),
        initial_text_utf8: raw_json.to_owned(),
        assumptions: vec!["branches locales".to_owned()],
        open_questions: vec!["seuil couverture?".to_owned()],
    })?;
    assert_eq!(draft_commit.draft.revision, Revision::new(1));

    let normalized = store.normalize_workflow_draft(NormalizeWorkflowDraftRequest {
        command_id: cmd_id(37),
        request_id: req_id(37),
        actor_id: fx.actor_id.clone(),
        draft_id: "wf-draft-intent-1".to_owned(),
        expected_revision: Revision::new(1),
    })?;
    assert!(normalized.changed);
    assert_eq!(normalized.normalized_text, r#"{"a":[3,2,1],"z":1}"#);
    assert_eq!(normalized.draft.revision, Revision::new(2));

    // 6. SimulateWorkflow: explored > max_paths refused; valid draft & version simulations succeed
    let bad_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(38),
        request_id: req_id(38),
        actor_id: fx.actor_id.clone(),
        simulation_id: "sim-over".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::Draft {
            draft_id: "wf-draft-intent-1".to_owned(),
        },
        validation_report_id: None,
        source_digest: normalized.draft.text_hash,
        scenario_name: "overflow".to_owned(),
        fixture_seed: 7,
        max_paths: 2,
        explored_paths_count: 5,
        unexplored_branches: vec![],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::BoundedPartial,
        content_hash: None,
    });
    assert!(matches!(bad_sim, Err(StoreError::InvalidArgument { .. })));

    let sim_draft = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(39),
        request_id: req_id(39),
        actor_id: fx.actor_id.clone(),
        simulation_id: "sim-draft-1".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::Draft {
            draft_id: "wf-draft-intent-1".to_owned(),
        },
        validation_report_id: None,
        source_digest: normalized.draft.text_hash,
        scenario_name: "nominal".to_owned(),
        fixture_seed: 42,
        max_paths: 8,
        explored_paths_count: 3,
        unexplored_branches: vec![],
        assumptions: json!({"stub": true}),
        trace: json!([{"step": "start"}]),
        limitations: vec!["no_side_effects".to_owned()],
        result_status: WorkflowSimulationStatus::Completed,
        content_hash: Some(fx.obj_hash_1),
    })?;
    assert_eq!(
        sim_draft.simulation.draft_id.as_deref(),
        Some("wf-draft-intent-1")
    );
    assert!(sim_draft.simulation.workflow_version_id.is_none());

    let sim_ver = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(40),
        request_id: req_id(40),
        actor_id: fx.actor_id,
        simulation_id: "sim-ver-1".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::PublishedVersion {
            workflow_version_id: fx.workflow_version_id,
        },
        validation_report_id: None,
        source_digest: fx.obj_hash_1,
        scenario_name: "published-nominal".to_owned(),
        fixture_seed: 99,
        max_paths: 4,
        explored_paths_count: 4,
        unexplored_branches: vec!["branch-fallback".to_owned()],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::BoundedPartial,
        content_hash: None,
    })?;
    assert!(sim_ver.simulation.draft_id.is_none());
    assert_eq!(
        sim_ver.simulation.workflow_version_id.as_deref(),
        Some("wf-v1")
    );

    let got_sim = store.get_workflow_simulation("sim-draft-1")?;
    assert_eq!(got_sim.value.explored_paths_count, 3);
    assert_eq!(
        got_sim.value.result_status,
        WorkflowSimulationStatus::Completed
    );

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet F017/F018/F003/F011 : secrets, autorisation, reprise, contexte, vue d'ensemble et processus"
)]
fn t_f017_f018_f003_f011_security_recovery_context_and_ops() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-sec-rec-ctx-proc")?;
    let fx = seed_core_fixture(&store)?;

    // 1. BeginSecretImport rejects unknown secret fields via deny_unknown_fields
    let injected_secret_json = json!({
        "command_id": cmd_id(50),
        "request_id": req_id(50),
        "actor_id": fx.actor_id,
        "import_session_id": "sis-bad",
        "namespace": "providers",
        "purpose": "api_key",
        "secret_kind": "api_key",
        "target_kind": "provider_profile",
        "target_id": "prof-1",
        "scope_kind": "user",
        "scope_id": "default",
        "client_kind": "cli",
        "ttl_ms": 60000,
        "secret_value": "MUST_NEVER_BE_ACCEPTED"
    });
    assert!(serde_json::from_value::<BeginSecretImportRequest>(injected_secret_json).is_err());

    let started_import = store.begin_secret_import(BeginSecretImportRequest {
        command_id: cmd_id(50),
        request_id: req_id(50),
        actor_id: fx.actor_id.clone(),
        import_session_id: "sis-1".to_owned(),
        namespace: "providers".to_owned(),
        purpose: "api_key".to_owned(),
        secret_kind: "api_key".to_owned(),
        target_kind: "provider_profile".to_owned(),
        target_id: "prof-1".to_owned(),
        scope_kind: "user".to_owned(),
        scope_id: "default".to_owned(),
        client_kind: SecretImportClientKind::Cli,
        ttl_ms: 60_000,
    })?;
    assert_eq!(
        started_import.session.state,
        SecretImportSessionState::Pending
    );
    assert!(started_import.session.secret_ref_id.is_none());

    // Seed secret_references row then complete_secret_import
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO secret_references
             (secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind, target_kind, target_id,
              scope_kind, scope_id, backend_kind, status, revision, created_at_ms, updated_at_ms)
             VALUES ('sec-ref-1', 'keychain://unleash/sec-ref-1', 'providers', 'api_key', 'api_key',
                     'provider_profile', 'prof-1', 'user', 'default', 'os_keychain', 'active', 1, ?1, ?1)",
            params![now.as_i64()],
        )?;
        Ok(())
    })?;

    let completed_import = store.complete_secret_import(CompleteSecretImportRequest {
        command_id: cmd_id(51),
        request_id: req_id(51),
        actor_id: fx.actor_id.clone(),
        import_session_id: "sis-1".to_owned(),
        expected_revision: Revision::new(1),
        secret_ref_id: "sec-ref-1".to_owned(),
    })?;
    assert_eq!(
        completed_import.session.state,
        SecretImportSessionState::Completed
    );
    assert_eq!(
        completed_import.session.secret_ref_id.as_deref(),
        Some("sec-ref-1")
    );

    // 2. RecordAuthorizationEvaluation: self-predecessor refused; linear chain succeeds
    let self_pred = store.record_authorization_evaluation(RecordAuthorizationEvaluationRequest {
        command_id: cmd_id(52),
        request_id: req_id(52),
        actor_id: fx.actor_id.clone(),
        authorization_evaluation_id: "ae-self".to_owned(),
        action_id: fx.action_id,
        predecessor_id: Some("ae-self".to_owned()),
        intent_digest: fx.obj_hash_1,
        state: AuthorizationEvaluationState::Authorizing,
        outcome: None,
        backoff_until_ms: None,
    });
    assert!(matches!(self_pred, Err(StoreError::InvalidArgument { .. })));

    let ae1 = store.record_authorization_evaluation(RecordAuthorizationEvaluationRequest {
        command_id: cmd_id(53),
        request_id: req_id(53),
        actor_id: fx.actor_id.clone(),
        authorization_evaluation_id: "ae-1".to_owned(),
        action_id: fx.action_id,
        predecessor_id: None,
        intent_digest: fx.obj_hash_1,
        state: AuthorizationEvaluationState::Authorizing,
        outcome: Some("pending_guard".to_owned()),
        backoff_until_ms: None,
    })?;
    assert_eq!(ae1.evaluation.revision, Revision::new(1));

    let ae2 = store.record_authorization_evaluation(RecordAuthorizationEvaluationRequest {
        command_id: cmd_id(54),
        request_id: req_id(54),
        actor_id: fx.actor_id.clone(),
        authorization_evaluation_id: "ae-2".to_owned(),
        action_id: fx.action_id,
        predecessor_id: Some("ae-1".to_owned()),
        intent_digest: fx.obj_hash_1,
        state: AuthorizationEvaluationState::Authorized,
        outcome: Some("allow".to_owned()),
        backoff_until_ms: None,
    })?;
    assert_eq!(ae2.evaluation.predecessor_id.as_deref(), Some("ae-1"));
    assert_eq!(ae2.evaluation.revision, Revision::new(2));

    // 3. RecordRecoveryReport
    let rec_report = store.record_recovery_report(RecordRecoveryReportRequest {
        command_id: cmd_id(55),
        request_id: req_id(55),
        actor_id: fx.actor_id.clone(),
        recovery_id: "rec-report-1".to_owned(),
        expected_revision: None,
        restore_id: None,
        state: RecoveryReportState::Completed,
        inventory_coverage: RecoveryInventoryCoverage::Complete,
        unresolved_count: 0,
        items: json!([]),
        frozen_scopes: vec![],
        ready_scopes: vec![fx.project_id.to_string()],
        capsule_ref: None,
        content_hash: Some(fx.obj_hash_1),
        started_at_ms: TimestampMs::new(1_000),
        completed_at_ms: Some(TimestampMs::new(1_500)),
    })?;
    assert_eq!(rec_report.report.state, RecoveryReportState::Completed);

    // 4. ResumeRecoveredInvocation: blocked while active attempt exists; succeeds once fenced
    let inv_str = fx.invocation_id.to_string();
    let auth_str = fx.authority.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO invocation_attempts
             (attempt_id, invocation_id, ordinal, authority_generation, daemon_epoch, fence, state, started_at_ms)
             VALUES ('att-active-1', ?1, 1, ?2, 1, 1, 'running', ?3)",
            params![inv_str, auth_str, now.as_i64()],
        )?;
        Ok(())
    })?;
    let blocked_resume = store.resume_recovered_invocation(ResumeRecoveredInvocationRequest {
        command_id: cmd_id(56),
        request_id: req_id(56),
        actor_id: fx.actor_id.clone(),
        invocation_id: fx.invocation_id,
        expected_revision: Revision::new(1),
        reason: "reprise trop tôt".to_owned(),
    });
    assert!(matches!(
        blocked_resume,
        Err(StoreError::RecoveryInProgress(_))
    ));

    // Mark attempt fenced -> resume succeeds
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "UPDATE invocation_attempts SET state = 'fenced', ended_at_ms = ?1 WHERE attempt_id = 'att-active-1'",
            params![now.as_i64()],
        )?;
        Ok(())
    })?;
    let resumed_inv = store.resume_recovered_invocation(ResumeRecoveredInvocationRequest {
        command_id: cmd_id(57),
        request_id: req_id(57),
        actor_id: fx.actor_id.clone(),
        invocation_id: fx.invocation_id,
        expected_revision: Revision::new(1),
        reason: "ancien exécuteur neutralisé".to_owned(),
    })?;
    assert_eq!(resumed_inv.state, "queued");
    assert_eq!(resumed_inv.revision, Revision::new(2));

    // 5. RequestContextCompaction + GetContextManifest + CompareContexts + GetInvocationManifest + ListInvocations
    let new_manifest_id = ManifestId::from_uuid(Uuid::from_u128(0x0501));
    let compacted = store.request_context_compaction(RequestContextCompactionRequest {
        command_id: cmd_id(58),
        request_id: req_id(58),
        actor_id: fx.actor_id.clone(),
        session_id: fx.session_id,
        expected_session_revision: Revision::new(1),
        new_manifest_id,
        content_hash: fx.obj_hash_2,
        schema_version: 1,
        reason: "fenêtre de contexte proche du plafond".to_owned(),
    })?;
    assert_eq!(compacted.manifest.parent_manifest_id, Some(fx.manifest_id));
    assert_eq!(compacted.session_revision, Revision::new(2));

    let got_man = store.get_context_manifest(new_manifest_id)?;
    assert_eq!(got_man.value.content_hash, fx.obj_hash_2);

    let compared = store.compare_contexts(fx.manifest_id, new_manifest_id)?;
    assert!(compared.value.same_session);
    assert!(compared.value.left_is_ancestor_of_right);
    assert!(!compared.value.same_content);
    assert_eq!(compared.value.byte_length_delta, Some(128));

    let inv_manifest = store.get_invocation_manifest(fx.invocation_id)?;
    assert_eq!(inv_manifest.value.effective_bundle_hash, fx.bundle_hash);
    assert_eq!(
        inv_manifest.value.context_manifest.manifest_id,
        fx.manifest_id
    );

    let inv_list = store.list_invocations(ListInvocationsQuery {
        project_id: Some(fx.project_id),
        agent_id: Some(fx.agent_id),
        run_id: Some(fx.run_id),
        state: Some("queued".to_owned()),
        limit: Some(20),
    })?;
    assert_eq!(inv_list.value.len(), 1);

    // 6. GetOperation (by ReceiptId & by ActorCommand)
    let op_by_receipt = store.get_operation(GetOperationQuery {
        lookup: OperationLookupKey::ReceiptId(compacted.receipt.receipt_id),
    })?;
    assert_eq!(op_by_receipt.value.command_type, "RequestContextCompaction");
    assert_eq!(
        op_by_receipt.value.lineage_status,
        OperationLineageStatus::Current
    );

    let op_by_cmd = store.get_operation(GetOperationQuery {
        lookup: OperationLookupKey::ActorCommand {
            actor_id: fx.actor_id.clone(),
            command_id: cmd_id(58),
        },
    })?;
    assert_eq!(op_by_cmd.value.receipt_id, compacted.receipt.receipt_id);

    // 7. GetOverview
    let overview = store.get_overview(Some(fx.project_id))?;
    assert_eq!(overview.value.projects_active, 1);
    assert_eq!(overview.value.missions_active, 1);
    assert_eq!(overview.value.runs_running, 2);
    assert!(overview.value.recovery.latest_recovery_id.as_deref() == Some("rec-report-1"));

    // 8. DiscoverTerminals + GetProcess + ListProcesses + StopProcess
    let terminals = store.discover_terminals(DiscoverTerminalsQuery {
        project_id: Some(fx.project_id),
        mission_id: Some(fx.mission_id),
        purpose_key: Some("test-runner".to_owned()),
        reusable_only: true,
        limit: Some(10),
    })?;
    assert_eq!(terminals.value.len(), 1);
    assert_eq!(
        terminals.value.first().map(|t| t.terminal_id),
        Some(fx.terminal_id)
    );

    let proc_rec = store.get_process(fx.process_id)?;
    assert_eq!(proc_rec.value.state, "live");
    assert_eq!(proc_rec.value.process_run_uuid, fx.process_run_uuid);

    let proc_list = store.list_processes(ListProcessesQuery {
        state: Some("live".to_owned()),
        authority_generation: Some(fx.authority),
        worktree_id: None,
        action_id: None,
        limit: Some(10),
    })?;
    assert_eq!(proc_list.value.len(), 1);

    let stale_stop = store.stop_process(StopProcessRequest {
        command_id: cmd_id(59),
        request_id: req_id(59),
        actor_id: fx.actor_id.clone(),
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(99),
        reason: "mauvaise révision".to_owned(),
    });
    assert!(matches!(
        stale_stop,
        Err(StoreError::RevisionConflict { .. })
    ));

    let stopped = store.stop_process(StopProcessRequest {
        command_id: cmd_id(60),
        request_id: req_id(60),
        actor_id: fx.actor_id,
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(1),
        reason: "arrêt gracieux demandé".to_owned(),
    })?;
    assert_eq!(stopped.action_state, "cancel_requested");
    assert_eq!(stopped.action_revision, Revision::new(2));
    // Process state stays `live` until OS observes actual exit (F011 invariant!)
    assert_eq!(stopped.process.state, "live");

    // 9. Negative invariants: IdempotencyConflict, terminal invocation, frozen scope, exited process
    let conflict = store.begin_secret_import(BeginSecretImportRequest {
        command_id: cmd_id(50),
        request_id: req_id(50),
        actor_id: ActorId::new("uid:1000")?,
        import_session_id: "sis-conflict".to_owned(),
        namespace: "other".to_owned(),
        purpose: "api_key".to_owned(),
        secret_kind: "api_key".to_owned(),
        target_kind: "provider_profile".to_owned(),
        target_id: "prof-1".to_owned(),
        scope_kind: "user".to_owned(),
        scope_id: "default".to_owned(),
        client_kind: SecretImportClientKind::Cli,
        ttl_ms: 60_000,
    });
    assert!(matches!(
        conflict,
        Err(StoreError::IdempotencyConflict { .. })
    ));

    let inv_str2 = fx.invocation_id.to_string();
    let proc_str2 = fx.process_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "UPDATE invocations SET state = 'completed', terminal_at_ms = ?1 WHERE invocation_id = ?2",
            params![now.as_i64(), inv_str2],
        )?;
        tx.execute(
            "UPDATE processes SET state = 'exited', exit_code = 0 WHERE process_id = ?1",
            params![proc_str2],
        )?;
        Ok(())
    })?;
    let terminal_resume = store.resume_recovered_invocation(ResumeRecoveredInvocationRequest {
        command_id: cmd_id(61),
        request_id: req_id(61),
        actor_id: ActorId::new("uid:1000")?,
        invocation_id: fx.invocation_id,
        expected_revision: Revision::new(2),
        reason: "reprise interdite sur invocation terminale".to_owned(),
    });
    assert!(matches!(
        terminal_resume,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    let stop_exited = store.stop_process(StopProcessRequest {
        command_id: cmd_id(62),
        request_id: req_id(62),
        actor_id: ActorId::new("uid:1000")?,
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(2),
        reason: "arrêt interdit sur processus déjà terminé".to_owned(),
    });
    assert!(matches!(
        stop_exited,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    store.shutdown()?;
    Ok(())
}
