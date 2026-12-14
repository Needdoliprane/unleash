// SPDX-License-Identifier: Apache-2.0
//! T-V1-STORE-2F — Couverture TDD Wave 2F pour `unleash-store` :
//! - Automatisations réutilisables et points de contrôle de supervision (F019) ;
//! - Décisions d'étapes, contrôle de run, normalisation et simulations de workflow (F005/F006) ;
//! - Import de secrets, évaluations d'autorisation, reprise, contexte, opérations,
//!   vue d'ensemble, terminaux et processus (F017/F018/F003/F011) ;
//! - Invariants adverses : lignée d'autorité avant lookup (`REQ-REC-005`/`007`), digest
//!   canonique sans `request_id`, atomicité CAS, `outcome_unknown`, gels `recovery_scope_freezes`.

use rusqlite::params;
use serde_json::json;
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, CommandId, InvocationId, ManifestId,
    MissionId, ProcessId, ProcessRunUuid, ProjectId, ReceiptId, RequestId, Revision, RunId,
    RunState, SessionId, Sha256Digest, StepId, StepState, TerminalId, TimestampMs,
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
use unleash_store::{
    ReceiptInspectionOutcome, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};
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

fn seed_scope_freeze(
    store: &UnleashStore,
    fx: &CoreFixture,
    restore_id: &str,
    scope_id: &str,
    global_freeze: bool,
) -> TestResult {
    let rest_id = restore_id.to_owned();
    let sc_id = scope_id.to_owned();
    let target_auth = fx.authority.to_string();
    let source_auth = AuthorityGeneration::from_uuid(Uuid::from_u128(0xDEAD_BEEF)).to_string();
    let cap_hash = fx.obj_hash_1.as_prefixed_str();
    let g_flag = i64::from(global_freeze);
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT OR IGNORE INTO restore_imports
             (restore_id, command_receipt_id, backup_id, source_authority_generation,
              target_authority_generation, capsule_object_hash, coverage, state,
              frozen_scopes_json, revision)
             VALUES (?1, 'rcpt-restore-seed', 'bkp-seed', ?2, ?3, ?4, 'partial', 'activated', '[]', 1)",
            params![rest_id, source_auth, target_auth, cap_hash],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO recovery_scope_freezes
             (scope_id, restore_id, reason, global_freeze, state, created_at_ms)
             VALUES (?1, ?2, 'gel de test 2F', ?3, 'frozen', ?4)",
            params![sc_id, rest_id, g_flag, now.as_i64()],
        )?;
        Ok(())
    })?;
    Ok(())
}

fn dispose_scope_freeze(store: &UnleashStore, scope_id: &str) -> TestResult {
    let sc_id = scope_id.to_owned();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "UPDATE recovery_scope_freezes
             SET state = 'disposed', disposed_at_ms = ?1
             WHERE scope_id = ?2",
            params![now.as_i64(), sc_id],
        )?;
        Ok(())
    })?;
    Ok(())
}

fn seed_workflow_validation_report(
    store: &UnleashStore,
    project_id: ProjectId,
    report_id: &str,
    report_json: &serde_json::Value,
) -> TestResult {
    let proj_str = project_id.to_string();
    let rep_id = report_id.to_owned();
    let rep_str = serde_json::to_string(report_json)?;
    let cat_digest = sha_fill('c')?.as_prefixed_str();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "INSERT OR IGNORE INTO workflow_validation_catalogues
             (project_id, catalogue_digest, manifest_jcs)
             VALUES (?1, ?2, X'7B7D')",
            params![proj_str, cat_digest],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO workflow_validation_reports
             (validation_report_id, project_id, catalogue_digest, report_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![rep_id, proj_str, cat_digest, rep_str],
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
    eval_run_id_2: RunId,
    eval_run_id_3: RunId,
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
    let eval_run_id_2 = RunId::from_uuid(Uuid::from_u128(0x0602));
    let eval_run_id_3 = RunId::from_uuid(Uuid::from_u128(0x0603));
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
    let er_id_2 = eval_run_id_2.to_string();
    let er_id_3 = eval_run_id_3.to_string();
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
             VALUES (?1, ?5, ?6, 'operational', 'run nominal', ?8, 'running', 1, ?9),
                    (?2, ?5, ?7, 'evaluation', 'run qualification 1', ?8, 'running', 1, ?9),
                    (?3, ?5, ?7, 'evaluation', 'run qualification 2', ?8, 'running', 1, ?9),
                    (?4, ?5, ?7, 'evaluation', 'run qualification 3', ?8, 'running', 1, ?9)",
            params![
                r_id,
                er_id,
                er_id_2,
                er_id_3,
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
        eval_run_id_2,
        eval_run_id_3,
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
    reason = "Scénario complet bout-en-bout F019 du brouillon à la révocation avec preuves adverses"
)]
fn t_f019_automations_full_lifecycle_and_invariants() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-f019-lifecycle")?;
    let fx = seed_core_fixture(&store)?;

    // 1. CreateAutomationDraft + idempotent replay with NEW request_id + inspect_command_receipt
    let create_req = CreateAutomationDraftRequest {
        command_id: cmd_id(1),
        request_id: req_id(1),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // Retry IPC avec un NOUVEAU request_id -> rejeu idempotent valide (B1/E2)
    let mut retry_req = create_req;
    retry_req.request_id = req_id(10_001);
    let replayed = store.create_automation_draft(retry_req)?;
    assert!(replayed.replayed);
    assert_eq!(replayed.receipt.receipt_id, created.receipt.receipt_id);

    let inspected = store.inspect_command_receipt(&fx.actor_id, cmd_id(1))?;
    assert!(
        matches!(inspected, ReceiptInspectionOutcome::Full(ref info) if info.receipt.receipt_id == created.receipt.receipt_id)
    );

    let fetched = store.get_automation_draft("ad-invoice-1")?;
    assert_eq!(fetched.value.entry_id, "invoice-reconcile");
    assert_eq!(fetched.value.origin_kind, AutomationOriginKind::Manual);

    // 2. SaveAutomationDraft (stale revision fails, current revision succeeds)
    let stale_save = store.save_automation_draft(SaveAutomationDraftRequest {
        command_id: cmd_id(2),
        request_id: req_id(2),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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

    // 5. ValidateAutomationDraft: incohérence passed=true vs result="failed" refusée (E3)
    let inconsistent_val = store.validate_automation_draft(ValidateAutomationDraftRequest {
        command_id: cmd_id(501),
        request_id: req_id(501),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(2),
        evaluation_report_id: "eval-rep-inconsistent".to_owned(),
        required_checks: json!(["schema"]),
        judge_policy: "deterministic.v1".to_owned(),
        result: "failed".to_owned(),
        passed: true,
        report_content_hash: fx.obj_hash_2,
    });
    assert!(matches!(
        inconsistent_val,
        Err(StoreError::InvalidArgument { .. })
    ));

    let validated = store.validate_automation_draft(ValidateAutomationDraftRequest {
        command_id: cmd_id(6),
        request_id: req_id(6),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // 6. PublishAutomationVersion sans évaluation `passed` refusée (E3)
    let no_eval_pub = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(601),
        request_id: req_id(601),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(3),
        automation_version_id: "auto-ver-no-eval".to_owned(),
        registry_version_id: "reg-ver-no-eval".to_owned(),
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
        no_eval_pub,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            ..
        })
    ));

    // Évaluation en échec ne suffit pas pour publier (E3)
    store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(602),
        request_id: req_id(602),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        evaluation_id: "aeval-failed-1".to_owned(),
        draft_id: "ad-invoice-1".to_owned(),
        draft_revision: Revision::new(3),
        candidate_content_hash: fx.obj_hash_2,
        qualification_workflow_version_id: fx.qual_workflow_version_id.clone(),
        evaluation_run_id: fx.eval_run_id_3,
        data_revision_id: None,
        automation_mode: AutomationMode::Replay,
        model_policy: AutomationModelPolicy::Forbidden,
        target_category: AutomationTargetCategory::Fixture,
        target_ref: "fixture://invoices-v1".to_owned(),
        evaluation_report_id: Some("eval-rep-draft-1".to_owned()),
        model_dispatch_count: 0,
        model_denied_attempt_count: 0,
        state: AutomationEvaluationState::Failed,
        limitations: vec![],
        completed_at_ms: None,
    })?;
    let failed_eval_pub = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(603),
        request_id: req_id(603),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(3),
        automation_version_id: "auto-ver-failed-eval".to_owned(),
        registry_version_id: "reg-ver-failed-eval".to_owned(),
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
        failed_eval_pub,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            ..
        })
    ));

    // EvaluateAutomationDraft (negative: replay with model_dispatch_count > 0 refused)
    let bad_eval = store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(7),
        request_id: req_id(7),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // Valid evaluations in replay AND supervised modes
    let evaluated = store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(8),
        request_id: req_id(8),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(802),
        request_id: req_id(802),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        evaluation_id: "aeval-sup-1".to_owned(),
        draft_id: "ad-invoice-1".to_owned(),
        draft_revision: Revision::new(3),
        candidate_content_hash: fx.obj_hash_2,
        qualification_workflow_version_id: fx.qual_workflow_version_id.clone(),
        evaluation_run_id: fx.eval_run_id_2,
        data_revision_id: None,
        automation_mode: AutomationMode::Supervised,
        model_policy: AutomationModelPolicy::AllowedBounded,
        target_category: AutomationTargetCategory::Fixture,
        target_ref: "fixture://invoices-v1".to_owned(),
        evaluation_report_id: Some("eval-rep-draft-1".to_owned()),
        model_dispatch_count: 1,
        model_denied_attempt_count: 0,
        state: AutomationEvaluationState::Passed,
        limitations: vec![],
        completed_at_ms: None,
    })?;

    let got_eval = store.get_automation_evaluation("aeval-1")?;
    assert_eq!(got_eval.value.state, AutomationEvaluationState::Passed);
    assert_eq!(got_eval.value.model_denied_attempt_count, 2);

    // 7. PublishAutomationVersion refuses non-publishable mode (`learn`) & `qualification_only` workflow
    let bad_mode_pub = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(9),
        request_id: req_id(9),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    let qual_only_pub = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(901),
        request_id: req_id(901),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-invoice-1".to_owned(),
        expected_draft_revision: Revision::new(3),
        automation_version_id: "auto-ver-qual".to_owned(),
        registry_version_id: "reg-ver-qual".to_owned(),
        scope_kind: "project".to_owned(),
        scope_owner_key: fx.project_id.to_string(),
        expected_previous_version: 0,
        parameter_schema_hash: fx.obj_hash_1,
        author_principal_id: fx.principal_id.clone(),
        discovery_receipt_id: fx.discovery_receipt_id.clone(),
        modes: vec![AutomationModePublicationSpec {
            automation_mode: "replay".to_owned(),
            workflow_version_id: fx.qual_workflow_version_id.clone(),
            model_policy: "forbidden".to_owned(),
            driver_manifest_hash: fx.obj_hash_1,
            contract_manifest_hash: fx.obj_hash_2,
        }],
    });
    assert!(matches!(
        qual_only_pub,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // Valid publication with replay + supervised
    let published = store.publish_automation_version(PublishAutomationVersionRequest {
        command_id: cmd_id(10),
        request_id: req_id(10),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // GetAutomationVersion + SearchAutomations (including LIKE wildcard escaping S3)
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

    let wildcard_search = store.search_automations(SearchAutomationsQuery {
        scope_kind: Some("project".to_owned()),
        scope_owner_key: Some(fx.project_id.to_string()),
        mode: None,
        publication_state: None,
        text_query: Some("%".to_owned()),
        limit: Some(10),
    })?;
    assert!(wildcard_search.value.is_empty());

    // Published draft cannot be mutated
    let mutate_published_draft = store.save_automation_draft(SaveAutomationDraftRequest {
        command_id: cmd_id(11),
        request_id: req_id(11),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // 8. RepairAutomation refuses mismatched entry_id (M1), succeeds on match without mutating version
    let bad_repair = store.repair_automation(RepairAutomationRequest {
        command_id: cmd_id(1201),
        request_id: req_id(1201),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-repair-bad".to_owned(),
        project_id: fx.project_id,
        entry_id: "wrong-entry".to_owned(),
        source_automation_version_id: "auto-ver-1".to_owned(),
        source_run_id: Some(fx.run_id),
        design_invocation_id: Some(fx.invocation_id),
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
        created_by_principal_id: fx.principal_id.clone(),
    });
    assert!(matches!(
        bad_repair,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    let repaired = store.repair_automation(RepairAutomationRequest {
        command_id: cmd_id(12),
        request_id: req_id(12),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // 9. DeprecateAutomationVersion -> cross-command conflict with Revoke (B1/E2) -> Revoke -> deprecate after revoke refused
    let dep = store.deprecate_automation_version(DeprecateAutomationVersionRequest {
        command_id: cmd_id(13),
        request_id: req_id(13),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        automation_version_id: "auto-ver-1".to_owned(),
        expected_registry_revision: Revision::new(1),
        reason: "remplacée par v2".to_owned(),
    })?;
    assert_eq!(dep.publication_state, "deprecated");
    assert_eq!(dep.registry_revision, Revision::new(2));

    // Réutiliser le même command_id sur RevokeAutomationVersion avec les mêmes champs métier -> IdempotencyConflict !
    let cross_cmd_conflict = store.revoke_automation_version(RevokeAutomationVersionRequest {
        command_id: cmd_id(13),
        request_id: req_id(13_002),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        automation_version_id: "auto-ver-1".to_owned(),
        expected_registry_revision: Revision::new(1),
        reason: "remplacée par v2".to_owned(),
    });
    assert!(matches!(
        cross_cmd_conflict,
        Err(StoreError::IdempotencyConflict { .. })
    ));

    let rev = store.revoke_automation_version(RevokeAutomationVersionRequest {
        command_id: cmd_id(14),
        request_id: req_id(14),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
    reason = "Scénario complet révisions de données immuables (atomicité CAS) et points de contrôle de supervision"
)]
fn t_f019_automation_data_revisions_and_supervision_checkpoints() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-f019-data-cp")?;
    let fx = seed_core_fixture(&store)?;

    // Atomicité CAS (B3/E4) : un échec de source_binding_id ne publie aucune référence live et libère le pin
    let failed_bytes = b"orphan,payload\n9,999\n".to_vec();
    let failed_hash = Sha256Digest::from_bytes(&failed_bytes);
    let failed_import = store.import_automation_data(ImportAutomationDataRequest {
        command_id: cmd_id(19),
        request_id: req_id(19),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        data_revision_id: "data-rev-fail".to_owned(),
        source_binding_id: "sb-absent".to_owned(),
        parent_data_revision_id: None,
        correction_provenance_ref: None,
        schema_hash: fx.obj_hash_1,
        parser_profile_hash: fx.obj_hash_2,
        content: AutomationDataContent::RawBytes {
            bytes: failed_bytes,
            media_type: "text/csv".to_owned(),
        },
        row_count: 1,
    });
    assert!(matches!(failed_import, Err(StoreError::NotFound(_))));
    let (live_refs, active_pins): (i64, i64) = store.read_snapshot(|conn, _| {
        let refs: i64 = conn.query_row(
            "SELECT COUNT(*) FROM object_references WHERE object_hash = ?1",
            [failed_hash.as_prefixed_str()],
            |r| r.get(0),
        )?;
        let pins: i64 = conn.query_row(
            "SELECT COUNT(*) FROM object_pins WHERE object_hash = ?1 AND state = 'active'",
            [failed_hash.as_prefixed_str()],
            |r| r.get(0),
        )?;
        Ok((refs, pins))
    })?;
    assert_eq!(live_refs, 0);
    assert_eq!(active_pins, 0);

    // ImportAutomationData with CAS RawBytes -> atomic publish + idempotent replay with NEW request_id
    let import_req = ImportAutomationDataRequest {
        command_id: cmd_id(20),
        request_id: req_id(20),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
    };
    let imported = store.import_automation_data(import_req.clone())?;
    assert_eq!(imported.revision.row_count, 2);
    assert!(imported.revision.validation_report_id.is_none());

    let mut import_retry = import_req;
    import_retry.request_id = req_id(20_001);
    let import_replayed = store.import_automation_data(import_retry)?;
    assert!(import_replayed.replayed);
    assert_eq!(
        import_replayed.receipt.receipt_id,
        imported.receipt.receipt_id
    );

    // ValidateAutomationData attaches validation_report_id ONCE
    let val_data = store.validate_automation_data(ValidateAutomationDataRequest {
        command_id: cmd_id(21),
        request_id: req_id(21),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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

    // Escalate on unknown succeeds -> blocked, then overwriting Escalate MUST fail (M4)
    let escalated = store.decide_supervision_checkpoint(DecideSupervisionCheckpointRequest {
        command_id: cmd_id(27),
        request_id: req_id(27),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    let overwrite_escalate =
        store.decide_supervision_checkpoint(DecideSupervisionCheckpointRequest {
            command_id: cmd_id(27_001),
            request_id: req_id(27_001),
            actor_id: fx.actor_id.clone(),
            authority_generation: fx.authority,
            checkpoint_id: "cp-op-1".to_owned(),
            expected_revision: Revision::new(2),
            decision: SupervisionDecision::Reconcile,
            decision_reason: "écrasement interdit".to_owned(),
            decision_evidence_bundle_id: None,
            supervisor_invocation_id: Some(fx.invocation_id),
        });
    assert!(matches!(
        overwrite_escalate,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    // Replay-mode run with supervisor_invocation_id: Some(...) MUST be refused (M3)
    let replay_run_id = RunId::from_uuid(Uuid::from_u128(0x0699));
    let replay_step_id = StepId::from_uuid(Uuid::from_u128(0x0799));
    let replay_run_str = replay_run_id.to_string();
    let replay_step_str = replay_step_id.to_string();
    let m_str = fx.mission_id.to_string();
    let qwf_str = fx.qual_workflow_version_id.clone();
    let b_str = fx.bundle_hash.as_prefixed_str();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO workflow_runs
             (run_id, mission_id, workflow_version_id, purpose, selection_reason,
              effective_bundle_hash, state, revision, started_at_ms)
             VALUES (?1, ?2, ?3, 'evaluation', 'run replay', ?4, 'running', 1, ?5)",
            params![replay_run_str, m_str, qwf_str, b_str, now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO step_instances
             (step_id, run_id, definition_node_id, iteration_vector, step_attempt, state, revision)
             VALUES (?1, ?2, 'node-replay', '[]', 1, 'running', 1)",
            params![replay_step_str, replay_run_str],
        )?;
        Ok(())
    })?;
    store.create_automation_draft(CreateAutomationDraftRequest {
        command_id: cmd_id(27_010),
        request_id: req_id(27_010),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-replay-cp".to_owned(),
        project_id: fx.project_id,
        entry_id: "entry-replay-cp".to_owned(),
        origin_kind: AutomationOriginKind::Manual,
        source_automation_version_id: None,
        source_run_id: None,
        discovery_receipt_id: None,
        design_invocation_id: None,
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
        created_by_principal_id: fx.principal_id,
    })?;
    store.evaluate_automation_draft(EvaluateAutomationDraftRequest {
        command_id: cmd_id(27_011),
        request_id: req_id(27_011),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        evaluation_id: "aeval-replay-cp".to_owned(),
        draft_id: "ad-replay-cp".to_owned(),
        draft_revision: Revision::new(1),
        candidate_content_hash: fx.obj_hash_1,
        qualification_workflow_version_id: fx.qual_workflow_version_id,
        evaluation_run_id: replay_run_id,
        data_revision_id: None,
        automation_mode: AutomationMode::Replay,
        model_policy: AutomationModelPolicy::Forbidden,
        target_category: AutomationTargetCategory::Fixture,
        target_ref: "fixture://replay-cp".to_owned(),
        evaluation_report_id: None,
        model_dispatch_count: 0,
        model_denied_attempt_count: 0,
        state: AutomationEvaluationState::Running,
        limitations: vec![],
        completed_at_ms: None,
    })?;
    let replay_sup_cp = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(27_002),
        request_id: req_id(27_002),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        checkpoint_id: "cp-replay-sup-bad".to_owned(),
        run_id: replay_run_id,
        step_id: replay_step_id,
        checkpoint_name: "replay-check".to_owned(),
        ordinal: 1,
        observation_status: SupervisionObservationStatus::Observed,
        safe_to_continue: true,
        effect_state: "observed_success".to_owned(),
        observation_evidence_id: None,
        supervisor_invocation_id: Some(fx.invocation_id),
    });
    assert!(matches!(
        replay_sup_cp,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ModelCallsForbidden),
            ..
        })
    ));

    // Terminal run/step MUST refuse new checkpoint (M3)
    let rr_term = replay_run_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "UPDATE workflow_runs SET state = 'succeeded', ended_at_ms = ?1 WHERE run_id = ?2",
            params![now.as_i64(), rr_term],
        )?;
        Ok(())
    })?;
    let term_cp = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(27_003),
        request_id: req_id(27_003),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        checkpoint_id: "cp-term-bad".to_owned(),
        run_id: replay_run_id,
        step_id: replay_step_id,
        checkpoint_name: "term-check".to_owned(),
        ordinal: 2,
        observation_status: SupervisionObservationStatus::Observed,
        safe_to_continue: true,
        effect_state: "observed_success".to_owned(),
        observation_evidence_id: None,
        supervisor_invocation_id: None,
    });
    assert!(matches!(
        term_cp,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    // Evaluation run checkpoint (purpose='evaluation') with observed + safe_to_continue=true -> Continue
    let eval_cp = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(28),
        request_id: req_id(28),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
    reason = "Scénario complet F005/F006 : décisions d'étape, contrôle de run, normalisation et simulations avec cas adverses"
)]
fn t_f005_f006_decisions_run_control_drafts_and_simulations() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-f005-f006")?;
    let fx = seed_core_fixture(&store)?;

    // 1. AcceptStep refuses contradictory advance_to (M6)
    let bad_accept = store.accept_step(AcceptStepRequest {
        command_id: cmd_id(299),
        request_id: req_id(299),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        decision_id: "dec-accept-bad".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: Some(0),
        evidence_bundle_id: None,
        reason: "contradictoire".to_owned(),
        payload: json!({}),
        advance_to: Some(StepState::Failed),
    });
    assert!(matches!(
        bad_accept,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // AcceptStep -> domain_decisions + advances step awaiting_decision -> running + replay with NEW request_id
    let accept_req = AcceptStepRequest {
        command_id: cmd_id(30),
        request_id: req_id(30),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        decision_id: "dec-accept-1".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: Some(0),
        evidence_bundle_id: Some("ev-bundle-1".to_owned()),
        reason: "sortie vérifiée".to_owned(),
        payload: json!({"note": "ok"}),
        advance_to: Some(StepState::Running),
    };
    let accepted = store.accept_step(accept_req.clone())?;
    assert_eq!(accepted.decision.decision_kind, "accept_step");
    assert_eq!(accepted.step_state, StepState::Running);
    assert_eq!(accepted.step_revision, Revision::new(2));

    let mut accept_retry = accept_req;
    accept_retry.request_id = req_id(30_001);
    let accepted_replay = store.accept_step(accept_retry)?;
    assert!(accepted_replay.replayed);
    assert_eq!(
        accepted_replay.receipt.receipt_id,
        accepted.receipt.receipt_id
    );

    let inspected = store.inspect_command_receipt(&fx.actor_id, cmd_id(30))?;
    assert!(
        matches!(inspected, ReceiptInspectionOutcome::Full(ref info) if info.receipt.receipt_id == accepted.receipt.receipt_id)
    );

    // 2. RequestCorrection -> domain_decisions + step -> blocked
    let corr = store.request_correction(RequestCorrectionRequest {
        command_id: cmd_id(31),
        request_id: req_id(31),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // 3. PauseRun (E6): while in_flight action exists, activities_reconciled=true MUST force Blocked!
    let stale_pause = store.pause_run(PauseRunRequest {
        command_id: cmd_id(32),
        request_id: req_id(32),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.run_id,
        expected_revision: Revision::new(99),
        activities_reconciled: true,
        reason: "pause test".to_owned(),
    });
    assert!(matches!(
        stale_pause,
        Err(StoreError::RevisionConflict { .. })
    ));

    let blocked_pause = store.pause_run(PauseRunRequest {
        command_id: cmd_id(321),
        request_id: req_id(321),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.run_id,
        expected_revision: Revision::new(1),
        activities_reconciled: true,
        reason: "pause avec action in_flight".to_owned(),
    })?;
    assert_eq!(blocked_pause.state, RunState::Blocked);
    assert_eq!(
        blocked_pause.pending_reconciliation_action_ids,
        vec![fx.action_id]
    );

    // CancelRun(reconcile_immediately=true) while action is cancel_requested MUST stay Cancelling (E6)
    let act_str = fx.action_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE actions SET state = 'cancel_requested' WHERE action_id = ?1",
            [act_str],
        )?;
        Ok(())
    })?;
    let cancelling = store.cancel_run(CancelRunRequest {
        command_id: cmd_id(35),
        request_id: req_id(35),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.run_id,
        expected_revision: Revision::new(2),
        reconcile_immediately: true,
        reason: "annulation avec action cancel_requested".to_owned(),
    })?;
    assert_eq!(cancelling.state, RunState::Cancelling);
    assert!(cancelling.ended_at_ms.is_none());
    assert_eq!(
        cancelling.pending_reconciliation_action_ids,
        vec![fx.action_id]
    );

    // Clean run (no active actions / invocations / workers): Pause -> Paused -> Resume -> Running -> Cancel(immediate) -> Cancelled
    let paused = store.pause_run(PauseRunRequest {
        command_id: cmd_id(33),
        request_id: req_id(33),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.eval_run_id,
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
        authority_generation: fx.authority,
        run_id: fx.eval_run_id,
        expected_revision: Revision::new(2),
        reason: "reprise".to_owned(),
    })?;
    assert_eq!(resumed.state, RunState::Running);
    assert_eq!(resumed.revision, Revision::new(3));

    let cancelled_clean = store.cancel_run(CancelRunRequest {
        command_id: cmd_id(351),
        request_id: req_id(351),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.eval_run_id,
        expected_revision: Revision::new(3),
        reconcile_immediately: true,
        reason: "annulation immédiate sans activité".to_owned(),
    })?;
    assert_eq!(cancelled_clean.state, RunState::Cancelled);
    assert!(cancelled_clean.ended_at_ms.is_some());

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

    // 5. DraftWorkflowFromIntent + NormalizeWorkflowDraft (replay preserves exact committed metadata B4/M5!)
    let raw_json = r#"{ "z": 1,   "a": [3, 2, 1] }"#;
    let draft_commit = store.draft_workflow_from_intent(DraftWorkflowFromIntentRequest {
        command_id: cmd_id(36),
        request_id: req_id(36),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "wf-draft-intent-1".to_owned(),
        project_id: fx.project_id,
        intent_text: "Exécuter tests puis publier rapport".to_owned(),
        initial_text_utf8: raw_json.to_owned(),
        assumptions: vec!["branches locales".to_owned()],
        open_questions: vec!["seuil couverture?".to_owned()],
    })?;
    assert_eq!(draft_commit.draft.revision, Revision::new(1));

    let norm_req = NormalizeWorkflowDraftRequest {
        command_id: cmd_id(37),
        request_id: req_id(37),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "wf-draft-intent-1".to_owned(),
        expected_revision: Revision::new(1),
    };
    let normalized = store.normalize_workflow_draft(norm_req.clone())?;
    assert!(normalized.changed);
    assert_eq!(normalized.normalized_text, r#"{"a":[3,2,1],"z":1}"#);
    assert_eq!(normalized.previous_byte_length, raw_json.len());
    assert_eq!(
        normalized.normalized_byte_length,
        normalized.normalized_text.len()
    );
    assert_ne!(normalized.previous_hash, normalized.normalized_hash);
    assert_eq!(normalized.draft.revision, Revision::new(2));

    // Rejeu idempotent avec NOUVEAU request_id : DOIT préserver changed=true, previous_hash, longueurs !
    let mut norm_retry = norm_req;
    norm_retry.request_id = req_id(37_001);
    let norm_replayed = store.normalize_workflow_draft(norm_retry)?;
    assert!(norm_replayed.replayed);
    assert!(norm_replayed.changed);
    assert_eq!(norm_replayed.previous_hash, normalized.previous_hash);
    assert_eq!(norm_replayed.normalized_hash, normalized.normalized_hash);
    assert_eq!(
        norm_replayed.previous_byte_length,
        normalized.previous_byte_length
    );
    assert_eq!(
        norm_replayed.normalized_byte_length,
        normalized.normalized_byte_length
    );

    // 6. SimulateWorkflow (E7):
    // - explored > max_paths refused
    // - Draft without validation_report_id refused
    // - Draft with invalid report refused
    // - Draft with digest mismatch refused
    // - PublishedVersion cross-project refused
    let bad_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(38),
        request_id: req_id(38),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    let missing_report_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(381),
        request_id: req_id(381),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        simulation_id: "sim-no-report".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::Draft {
            draft_id: "wf-draft-intent-1".to_owned(),
        },
        validation_report_id: None,
        source_digest: normalized.draft.text_hash,
        scenario_name: "no-report".to_owned(),
        fixture_seed: 7,
        max_paths: 4,
        explored_paths_count: 1,
        unexplored_branches: vec![],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::Completed,
        content_hash: None,
    });
    assert!(matches!(
        missing_report_sim,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            ..
        })
    ));

    seed_workflow_validation_report(
        &store,
        fx.project_id,
        "wvr-invalid-1",
        &json!({
            "status": "invalid",
            "draft_id": "wf-draft-intent-1",
            "draft_digest": normalized.draft.text_hash.as_prefixed_str(),
        }),
    )?;
    let invalid_report_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(382),
        request_id: req_id(382),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        simulation_id: "sim-invalid-report".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::Draft {
            draft_id: "wf-draft-intent-1".to_owned(),
        },
        validation_report_id: Some("wvr-invalid-1".to_owned()),
        source_digest: normalized.draft.text_hash,
        scenario_name: "invalid-report".to_owned(),
        fixture_seed: 7,
        max_paths: 4,
        explored_paths_count: 1,
        unexplored_branches: vec![],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::Completed,
        content_hash: None,
    });
    assert!(matches!(
        invalid_report_sim,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    seed_workflow_validation_report(
        &store,
        fx.project_id,
        "wvr-valid-1",
        &json!({
            "status": "valid",
            "draft_id": "wf-draft-intent-1",
            "draft_digest": normalized.draft.text_hash.as_prefixed_str(),
        }),
    )?;

    let mismatch_digest_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(383),
        request_id: req_id(383),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        simulation_id: "sim-bad-digest".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::Draft {
            draft_id: "wf-draft-intent-1".to_owned(),
        },
        validation_report_id: Some("wvr-valid-1".to_owned()),
        source_digest: fx.obj_hash_2,
        scenario_name: "bad-digest".to_owned(),
        fixture_seed: 7,
        max_paths: 4,
        explored_paths_count: 1,
        unexplored_branches: vec![],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::Completed,
        content_hash: None,
    });
    assert!(matches!(
        mismatch_digest_sim,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            ..
        })
    ));

    let sim_draft = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(39),
        request_id: req_id(39),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        simulation_id: "sim-draft-1".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::Draft {
            draft_id: "wf-draft-intent-1".to_owned(),
        },
        validation_report_id: Some("wvr-valid-1".to_owned()),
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

    // Cross-project PublishedVersion simulation MUST fail (ScopeDenied)
    let other_project_id = ProjectId::from_uuid(Uuid::from_u128(0x0199));
    let other_proj_str = other_project_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO projects (project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
             VALUES (?1, 'Autre Projet', 5, 'active', 1, ?2, ?2)",
            params![other_proj_str, now.as_i64()],
        )?;
        Ok(())
    })?;
    let cross_proj_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(399),
        request_id: req_id(399),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        simulation_id: "sim-cross-proj".to_owned(),
        project_id: other_project_id,
        target: WorkflowSimulationTarget::PublishedVersion {
            workflow_version_id: fx.workflow_version_id.clone(),
        },
        validation_report_id: None,
        source_digest: fx.obj_hash_1,
        scenario_name: "cross".to_owned(),
        fixture_seed: 1,
        max_paths: 4,
        explored_paths_count: 1,
        unexplored_branches: vec![],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::Completed,
        content_hash: None,
    });
    assert!(matches!(
        cross_proj_sim,
        Err(StoreError::ScopeDenied { .. })
    ));

    let sim_ver = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(40),
        request_id: req_id(40),
        actor_id: fx.actor_id,
        authority_generation: fx.authority,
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
    reason = "Scénario complet F017/F018/F003/F011 avec tous les contrôles adverses E8–E11, B2, M7"
)]
fn t_f017_f018_f003_f011_security_recovery_context_and_ops() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-sec-rec-ctx-proc")?;
    let fx = seed_core_fixture(&store)?;

    // 0. Aller-retour Serde JSON complet pour les 3 variantes d'OperationLookupKey (B2)
    let keys = [
        OperationLookupKey::ReceiptId {
            receipt_id: ReceiptId::from_uuid(Uuid::from_u128(0xABCD)),
        },
        OperationLookupKey::ActorCommand {
            actor_id: fx.actor_id.clone(),
            command_id: cmd_id(50),
        },
        OperationLookupKey::RequestId {
            request_id: req_id(50),
        },
    ];
    for key in &keys {
        let encoded = serde_json::to_string(key)?;
        let decoded: OperationLookupKey = serde_json::from_str(&encoded)?;
        assert_eq!(&decoded, key);
    }

    // 1. BeginSecretImport rejects unknown secret fields via deny_unknown_fields + replay with NEW request_id
    let injected_secret_json = json!({
        "command_id": cmd_id(50),
        "request_id": req_id(50),
        "actor_id": fx.actor_id,
        "authority_generation": fx.authority,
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

    let begin_req = BeginSecretImportRequest {
        command_id: cmd_id(50),
        request_id: req_id(50),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
    };
    let started_import = store.begin_secret_import(begin_req.clone())?;
    assert_eq!(
        started_import.session.state,
        SecretImportSessionState::Pending
    );
    assert!(started_import.session.secret_ref_id.is_none());

    let mut begin_retry = begin_req;
    begin_retry.request_id = req_id(50_001);
    let begin_replayed = store.begin_secret_import(begin_retry)?;
    assert!(begin_replayed.replayed);
    assert_eq!(
        begin_replayed.receipt.receipt_id,
        started_import.receipt.receipt_id
    );

    // Seed secret_references: inactive, scope-divergent, and valid active (E8)
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO secret_references
             (secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind, target_kind, target_id,
              scope_kind, scope_id, backend_kind, status, revision, created_at_ms, updated_at_ms)
             VALUES
             ('sec-ref-pending', 'keychain://unleash/p', 'providers', 'api_key', 'api_key',
              'provider_profile', 'prof-1', 'user', 'default', 'os_keychain', 'pending_import', 1, ?1, ?1),
             ('sec-ref-bad-scope', 'keychain://unleash/bs', 'providers', 'api_key', 'api_key',
              'provider_profile', 'prof-1', 'project', 'other-scope', 'os_keychain', 'active', 1, ?1, ?1),
             ('sec-ref-1', 'keychain://unleash/sec-ref-1', 'providers', 'api_key', 'api_key',
              'provider_profile', 'prof-1', 'user', 'default', 'os_keychain', 'active', 1, ?1, ?1)",
            params![now.as_i64()],
        )?;
        Ok(())
    })?;

    // Status != active refused (E8)
    let inactive_ref = store.complete_secret_import(CompleteSecretImportRequest {
        command_id: cmd_id(501),
        request_id: req_id(501),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        import_session_id: "sis-1".to_owned(),
        expected_revision: Revision::new(1),
        secret_ref_id: "sec-ref-pending".to_owned(),
    });
    assert!(matches!(
        inactive_ref,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // Scope divergent refused (E8)
    let bad_scope_ref = store.complete_secret_import(CompleteSecretImportRequest {
        command_id: cmd_id(502),
        request_id: req_id(502),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        import_session_id: "sis-1".to_owned(),
        expected_revision: Revision::new(1),
        secret_ref_id: "sec-ref-bad-scope".to_owned(),
    });
    assert!(matches!(
        bad_scope_ref,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // Expired session (now >= expires_at_ms) refused (E8)
    store.begin_secret_import(BeginSecretImportRequest {
        command_id: cmd_id(503),
        request_id: req_id(503),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        import_session_id: "sis-expired".to_owned(),
        namespace: "providers".to_owned(),
        purpose: "api_key".to_owned(),
        secret_kind: "api_key".to_owned(),
        target_kind: "provider_profile".to_owned(),
        target_id: "prof-1".to_owned(),
        scope_kind: "user".to_owned(),
        scope_id: "default".to_owned(),
        client_kind: SecretImportClientKind::Cli,
        ttl_ms: 1,
    })?;
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "UPDATE secret_import_sessions SET expires_at_ms = ?1 WHERE import_session_id = 'sis-expired'",
            params![now.as_i64()],
        )?;
        Ok(())
    })?;
    let expired_complete = store.complete_secret_import(CompleteSecretImportRequest {
        command_id: cmd_id(504),
        request_id: req_id(504),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        import_session_id: "sis-expired".to_owned(),
        expected_revision: Revision::new(1),
        secret_ref_id: "sec-ref-1".to_owned(),
    });
    assert!(matches!(
        expired_complete,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ReceiptValidationExpired),
            ..
        })
    ));

    let completed_import = store.complete_secret_import(CompleteSecretImportRequest {
        command_id: cmd_id(51),
        request_id: req_id(51),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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

    // 2. RecordAuthorizationEvaluation: self-predecessor & second root (None) refused (E11)
    let self_pred = store.record_authorization_evaluation(RecordAuthorizationEvaluationRequest {
        command_id: cmd_id(52),
        request_id: req_id(52),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
        authorization_evaluation_id: "ae-1".to_owned(),
        action_id: fx.action_id,
        predecessor_id: None,
        intent_digest: fx.obj_hash_1,
        state: AuthorizationEvaluationState::Authorizing,
        outcome: Some("pending_guard".to_owned()),
        backoff_until_ms: None,
    })?;
    assert_eq!(ae1.evaluation.revision, Revision::new(1));

    // Seconde racine (predecessor_id: None) sur la même action -> refusée (E11)
    let second_root = store.record_authorization_evaluation(RecordAuthorizationEvaluationRequest {
        command_id: cmd_id(531),
        request_id: req_id(531),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        authorization_evaluation_id: "ae-root-2".to_owned(),
        action_id: fx.action_id,
        predecessor_id: None,
        intent_digest: fx.obj_hash_1,
        state: AuthorizationEvaluationState::Authorized,
        outcome: None,
        backoff_until_ms: None,
    });
    assert!(matches!(
        second_root,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    let ae2 = store.record_authorization_evaluation(RecordAuthorizationEvaluationRequest {
        command_id: cmd_id(54),
        request_id: req_id(54),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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

    // 4. ResumeRecoveredInvocation: blocked by active attempt AND by real recovery_scope_freezes on run_id (E9)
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
        authority_generation: fx.authority,
        invocation_id: fx.invocation_id,
        expected_revision: Revision::new(1),
        reason: "reprise trop tôt".to_owned(),
    });
    assert!(matches!(
        blocked_resume,
        Err(StoreError::RecoveryInProgress(_))
    ));

    // Neutralise attempt, then freeze run_id in recovery_scope_freezes -> resume MUST be blocked (E9)
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "UPDATE invocation_attempts SET state = 'fenced', ended_at_ms = ?1 WHERE attempt_id = 'att-active-1'",
            params![now.as_i64()],
        )?;
        Ok(())
    })?;
    let run_scope = fx.run_id.to_string();
    seed_scope_freeze(&store, &fx, "rest-run-freeze", &run_scope, false)?;

    // Also test GetOverview(Some(project_id)) filters recovery_scope_freezes by project (M7)
    let other_proj = ProjectId::from_uuid(Uuid::from_u128(0x0188));
    seed_scope_freeze(
        &store,
        &fx,
        "rest-other-proj",
        &other_proj.to_string(),
        false,
    )?;
    let overview_proj = store.get_overview(Some(fx.project_id))?;
    assert_eq!(overview_proj.value.recovery.frozen_scopes_count, 1);
    let overview_global = store.get_overview(None)?;
    assert_eq!(overview_global.value.recovery.frozen_scopes_count, 2);

    let frozen_run_resume = store.resume_recovered_invocation(ResumeRecoveredInvocationRequest {
        command_id: cmd_id(561),
        request_id: req_id(561),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        invocation_id: fx.invocation_id,
        expected_revision: Revision::new(1),
        reason: "gel run actif".to_owned(),
    });
    assert!(matches!(
        frozen_run_resume,
        Err(StoreError::RecoveryInProgress(_))
    ));

    // Dispose freezes -> resume succeeds
    dispose_scope_freeze(&store, &run_scope)?;
    dispose_scope_freeze(&store, &other_proj.to_string())?;

    let resumed_inv = store.resume_recovered_invocation(ResumeRecoveredInvocationRequest {
        command_id: cmd_id(57),
        request_id: req_id(57),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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

    // 6. GetOperation (by ReceiptId, ActorCommand, RequestId) + inspect_command_receipt
    let op_by_receipt = store.get_operation(GetOperationQuery {
        lookup: OperationLookupKey::ReceiptId {
            receipt_id: compacted.receipt.receipt_id,
        },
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

    let op_by_req = store.get_operation(GetOperationQuery {
        lookup: OperationLookupKey::RequestId {
            request_id: req_id(58),
        },
    })?;
    assert_eq!(op_by_req.value.receipt_id, compacted.receipt.receipt_id);

    let inspected = store.inspect_command_receipt(&fx.actor_id, cmd_id(58))?;
    assert!(
        matches!(inspected, ReceiptInspectionOutcome::Full(ref info) if info.receipt.receipt_id == compacted.receipt.receipt_id)
    );

    // 7. GetOverview
    let overview = store.get_overview(Some(fx.project_id))?;
    assert_eq!(overview.value.projects_active, 1);
    assert_eq!(overview.value.missions_active, 1);
    assert_eq!(overview.value.runs_running, 4);
    assert_eq!(
        overview.value.recovery.latest_recovery_id.as_deref(),
        Some("rec-report-1")
    );

    // 8. DiscoverTerminals + GetProcess + ListProcesses + StopProcess (E10)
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

    // Process in identity_mismatch MUST fail with IdentityUnverified (E10)
    let proc_id_str = fx.process_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE processes SET state = 'identity_mismatch' WHERE process_id = ?1",
            [proc_id_str],
        )?;
        Ok(())
    })?;
    let mismatch_stop = store.stop_process(StopProcessRequest {
        command_id: cmd_id(589),
        request_id: req_id(589),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(1),
        reason: "PID potentiellement réutilisé".to_owned(),
    });
    assert!(matches!(
        mismatch_stop,
        Err(StoreError::IdentityUnverified(_))
    ));

    // Restore live; test outcome_unknown owning action -> ActionOutcomeUnknown (E10)
    let proc_id_str2 = fx.process_id.to_string();
    let act_id_str = fx.action_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE processes SET state = 'live' WHERE process_id = ?1",
            [proc_id_str2],
        )?;
        tx.execute(
            "UPDATE actions SET state = 'outcome_unknown' WHERE action_id = ?1",
            [act_id_str],
        )?;
        Ok(())
    })?;
    let unknown_action_stop = store.stop_process(StopProcessRequest {
        command_id: cmd_id(590),
        request_id: req_id(590),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(1),
        reason: "action inconnue".to_owned(),
    });
    assert!(matches!(
        unknown_action_stop,
        Err(StoreError::ActionOutcomeUnknown { .. })
    ));

    // Terminal owning action -> TerminalImmutable (E10)
    let act_id_str2 = fx.action_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE actions SET state = 'observed_success' WHERE action_id = ?1",
            [act_id_str2],
        )?;
        Ok(())
    })?;
    let terminal_action_stop = store.stop_process(StopProcessRequest {
        command_id: cmd_id(591),
        request_id: req_id(591),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(1),
        reason: "action terminale".to_owned(),
    });
    assert!(matches!(
        terminal_action_stop,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            ..
        })
    ));

    // Restore in_flight -> stale revision refused -> valid stop succeeds
    let act_id_str3 = fx.action_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE actions SET state = 'in_flight' WHERE action_id = ?1",
            [act_id_str3],
        )?;
        Ok(())
    })?;
    let stale_stop = store.stop_process(StopProcessRequest {
        command_id: cmd_id(59),
        request_id: req_id(59),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
        process_id: fx.process_id,
        process_run_uuid: fx.process_run_uuid,
        expected_revision: Revision::new(1),
        reason: "arrêt gracieux demandé".to_owned(),
    })?;
    assert_eq!(stopped.action_state, "cancel_requested");
    assert_eq!(stopped.action_revision, Revision::new(2));
    // Process state stays `live` until OS observes actual exit (F011 invariant!)
    assert_eq!(stopped.process.state, "live");

    // 9. Negative invariants: IdempotencyConflict, terminal invocation, exited process
    let conflict = store.begin_secret_import(BeginSecretImportRequest {
        command_id: cmd_id(50),
        request_id: req_id(50_999),
        actor_id: ActorId::new("uid:1000")?,
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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
        authority_generation: fx.authority,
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adverses transverses : StaleAuthorityGeneration avant lookup, outcome_unknown sur AcceptStep/RequestCorrection/PauseRun et gels réels"
)]
fn t_wave2f_authority_lineage_unknown_outcomes_and_scope_freezes() -> TestResult {
    let (_dir, store) = open_test_store("store-2f-adverse-transverse")?;
    let fx = seed_core_fixture(&store)?;
    let stale_auth = AuthorityGeneration::from_uuid(Uuid::from_u128(0xBAD0_0001));

    // 1. Commit one command per module, then re-send the SAME command_id with stale authority ->
    // MUST return StaleAuthorityGeneration BEFORE command_receipts lookup (B1/E1, REQ-REC-005/007)!
    let draft_req = CreateAutomationDraftRequest {
        command_id: cmd_id(700),
        request_id: req_id(700),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-stale-test".to_owned(),
        project_id: fx.project_id,
        entry_id: "entry-stale".to_owned(),
        origin_kind: AutomationOriginKind::Manual,
        source_automation_version_id: None,
        source_run_id: None,
        discovery_receipt_id: None,
        design_invocation_id: None,
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
        created_by_principal_id: fx.principal_id.clone(),
    };
    store.create_automation_draft(draft_req.clone())?;
    let mut stale_draft = draft_req;
    stale_draft.authority_generation = stale_auth;
    assert!(matches!(
        store.create_automation_draft(stale_draft),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));

    let intent_req = DraftWorkflowFromIntentRequest {
        command_id: cmd_id(701),
        request_id: req_id(701),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "wf-stale-test".to_owned(),
        project_id: fx.project_id,
        intent_text: "test stale".to_owned(),
        initial_text_utf8: "{}".to_owned(),
        assumptions: vec![],
        open_questions: vec![],
    };
    store.draft_workflow_from_intent(intent_req.clone())?;
    let mut stale_intent = intent_req;
    stale_intent.authority_generation = stale_auth;
    assert!(matches!(
        store.draft_workflow_from_intent(stale_intent),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));

    let sec_req = BeginSecretImportRequest {
        command_id: cmd_id(702),
        request_id: req_id(702),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        import_session_id: "sis-stale-test".to_owned(),
        namespace: "providers".to_owned(),
        purpose: "api_key".to_owned(),
        secret_kind: "api_key".to_owned(),
        target_kind: "provider_profile".to_owned(),
        target_id: "prof-1".to_owned(),
        scope_kind: "user".to_owned(),
        scope_id: "default".to_owned(),
        client_kind: SecretImportClientKind::Cli,
        ttl_ms: 60_000,
    };
    store.begin_secret_import(sec_req.clone())?;
    let mut stale_sec = sec_req;
    stale_sec.authority_generation = stale_auth;
    assert!(matches!(
        store.begin_secret_import(stale_sec),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));

    // 2. outcome_unknown on step blocks BOTH AcceptStep (even advance_to=None/Running!) AND RequestCorrection (E5)
    let act_str = fx.action_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE actions SET state = 'outcome_unknown' WHERE action_id = ?1",
            [act_str],
        )?;
        Ok(())
    })?;

    let accept_with_unknown = store.accept_step(AcceptStepRequest {
        command_id: cmd_id(710),
        request_id: req_id(710),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        decision_id: "dec-unk-acc".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: None,
        evidence_bundle_id: None,
        reason: "ne doit pas passer".to_owned(),
        payload: json!({}),
        advance_to: Some(StepState::Running),
    });
    assert!(matches!(
        accept_with_unknown,
        Err(StoreError::ActionOutcomeUnknown { .. })
    ));

    let corr_with_unknown = store.request_correction(RequestCorrectionRequest {
        command_id: cmd_id(711),
        request_id: req_id(711),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        decision_id: "dec-unk-corr".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: None,
        evidence_bundle_id: None,
        reason: "ne doit pas passer non plus".to_owned(),
        payload: json!({}),
    });
    assert!(matches!(
        corr_with_unknown,
        Err(StoreError::ActionOutcomeUnknown { .. })
    ));

    // PauseRun with outcome_unknown forces Blocked (E6)
    let pause_unk = store.pause_run(PauseRunRequest {
        command_id: cmd_id(712),
        request_id: req_id(712),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.run_id,
        expected_revision: Revision::new(1),
        activities_reconciled: true,
        reason: "pause sur outcome_unknown".to_owned(),
    })?;
    assert_eq!(pause_unk.state, RunState::Blocked);

    // 3. AcceptStep & RequestCorrection refused when run is cancelling or terminal (E5/M6)
    let act_str2 = fx.action_id.to_string();
    let run_str = fx.run_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
        tx.execute(
            "UPDATE actions SET state = 'observed_success' WHERE action_id = ?1",
            [act_str2],
        )?;
        tx.execute(
            "UPDATE workflow_runs SET state = 'cancelling' WHERE run_id = ?1",
            [run_str],
        )?;
        Ok(())
    })?;
    let accept_cancelling = store.accept_step(AcceptStepRequest {
        command_id: cmd_id(713),
        request_id: req_id(713),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        decision_id: "dec-cancelling".to_owned(),
        step_id: fx.step_id,
        expected_step_revision: Revision::new(1),
        decided_by_principal_id: fx.principal_id.clone(),
        owner_epoch: None,
        evidence_bundle_id: None,
        reason: "run cancelling".to_owned(),
        payload: json!({}),
        advance_to: None,
    });
    assert!(matches!(
        accept_cancelling,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // 4. Real recovery_scope_freezes on project_id blocks mutations across all 3 Wave 2F modules!
    let proj_scope = fx.project_id.to_string();
    seed_scope_freeze(&store, &fx, "rest-proj-freeze", &proj_scope, false)?;

    let frozen_auto = store.create_automation_draft(CreateAutomationDraftRequest {
        command_id: cmd_id(720),
        request_id: req_id(720),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        draft_id: "ad-frozen".to_owned(),
        project_id: fx.project_id,
        entry_id: "entry-frozen".to_owned(),
        origin_kind: AutomationOriginKind::Manual,
        source_automation_version_id: None,
        source_run_id: None,
        discovery_receipt_id: None,
        design_invocation_id: None,
        content_hash: fx.obj_hash_1,
        supported_modes: vec!["replay".to_owned()],
        created_by_principal_id: fx.principal_id,
    });
    assert!(matches!(
        frozen_auto,
        Err(StoreError::RecoveryInProgress(_))
    ));

    let frozen_cancel = store.cancel_run(CancelRunRequest {
        command_id: cmd_id(721),
        request_id: req_id(721),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        run_id: fx.eval_run_id,
        expected_revision: Revision::new(1),
        reconcile_immediately: false,
        reason: "cancel sous gel".to_owned(),
    });
    assert!(matches!(
        frozen_cancel,
        Err(StoreError::RecoveryInProgress(_))
    ));

    let frozen_sim = store.simulate_workflow(SimulateWorkflowRequest {
        command_id: cmd_id(722),
        request_id: req_id(722),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        simulation_id: "sim-frozen".to_owned(),
        project_id: fx.project_id,
        target: WorkflowSimulationTarget::PublishedVersion {
            workflow_version_id: fx.workflow_version_id,
        },
        validation_report_id: None,
        source_digest: fx.obj_hash_1,
        scenario_name: "frozen".to_owned(),
        fixture_seed: 1,
        max_paths: 2,
        explored_paths_count: 1,
        unexplored_branches: vec![],
        assumptions: json!({}),
        trace: json!([]),
        limitations: vec![],
        result_status: WorkflowSimulationStatus::Completed,
        content_hash: None,
    });
    assert!(matches!(frozen_sim, Err(StoreError::RecoveryInProgress(_))));

    // Global agent (project_id IS NULL) running on a run whose project is frozen MUST be blocked (E9)!
    let global_agent = AgentId::from_uuid(Uuid::from_u128(0x0399));
    let global_sess = SessionId::from_uuid(Uuid::from_u128(0x0499));
    let global_inv = InvocationId::from_uuid(Uuid::from_u128(0x0899));
    let agent_id_str = global_agent.to_string();
    let session_id_str = global_sess.to_string();
    let invocation_id_str = global_inv.to_string();
    let eval_run_str = fx.eval_run_id.to_string();
    let manifest_str = fx.manifest_id.to_string();
    let bundle_str = fx.bundle_hash.as_prefixed_str();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO agents (agent_id, level, project_id, state, revision)
             VALUES (?1, 'N+2', NULL, 'active', 1)",
            [&agent_id_str],
        )?;
        tx.execute(
            "INSERT INTO sessions (session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
             VALUES (?1, ?2, ?3, 1, 'open', ?4)",
            params![session_id_str, agent_id_str, manifest_str, now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO invocations
             (invocation_id, agent_id, session_id, trigger_event_id, run_id, effective_bundle_hash,
              context_manifest_id, state, admission_class, revision, created_at_ms)
             VALUES (?1, ?2, ?3, 'evt-seed-1', ?4, ?5, ?6, 'reconciling', 'work', 1, ?7)",
            params![
                invocation_id_str,
                agent_id_str,
                session_id_str,
                eval_run_str,
                bundle_str,
                manifest_str,
                now.as_i64()
            ],
        )?;
        Ok(())
    })?;

    let frozen_global_inv = store.resume_recovered_invocation(ResumeRecoveredInvocationRequest {
        command_id: cmd_id(723),
        request_id: req_id(723),
        actor_id: fx.actor_id,
        authority_generation: fx.authority,
        invocation_id: global_inv,
        expected_revision: Revision::new(1),
        reason: "agent global sur run de projet gelé".to_owned(),
    });
    assert!(matches!(
        frozen_global_inv,
        Err(StoreError::RecoveryInProgress(_))
    ));

    store.shutdown()?;
    Ok(())
}

fn commit_m55_scoped_workflow_run(
    store: &UnleashStore,
    fx: &CoreFixture,
    ws_run_id: RunId,
) -> TestResult {
    let mut payload = serde_json::Map::new();
    payload.insert("run_id".to_owned(), json!(ws_run_id.to_string()));
    store.commit_command(unleash_store::CommitCommandRequest {
        actor_id: fx.actor_id.clone(),
        envelope: unleash_protocol::CommandEnvelope {
            protocol_version: unleash_protocol::ProtocolVersion,
            request_id: req_id(901),
            command_id: cmd_id(901),
            authority_generation: fx.authority,
            actor_ref: Some(fx.actor_id.to_string()),
            project_id: Some(fx.project_id),
            aggregate_id: ws_run_id.as_uuid(),
            expected_revision: Revision::new(0),
            command_type: "CreateWorkflowRun".to_owned(),
            payload,
        },
        target_aggregate: unleash_store::AggregateKind::WorkflowRun,
        operation_id: None,
        receipt_state: unleash_protocol::ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: unleash_store::CommandMutation::CreateWorkflowRun {
            run_id: ws_run_id,
            mission_id: fx.mission_id,
            workflow_version_id: fx.workflow_version_id.clone(),
            purpose: "operational".to_owned(),
            candidate_ref: None,
            predecessor_run_id: None,
            selection_reason: "m55-workspace-b".to_owned(),
            effective_bundle_hash: fx.bundle_hash,
        },
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })?;
    Ok(())
}

#[test]
fn t_m55_store_persists_data_workspace_id_and_blocks_cross_workspace_checkpoint_resume()
-> TestResult {
    let ws_b = Uuid::from_u128(0xbbbb_bbbb_bbbb_4bbb_8bbb_bbbb_bbbb_bbbb);
    let ws_d = Uuid::from_u128(0xdddd_dddd_dddd_4ddd_8ddd_dddd_dddd_dddd);
    let ws_b_str = ws_b.hyphenated().to_string();

    let dir = local_test_dir("m55-store-ws-b")?;
    let cfg = StoreConfig::new(dir.path().join("store")).with_data_workspace_id(ws_b);
    let store = UnleashStore::open(cfg)?;
    store.initialize_daemon_principals()?;
    let fx = seed_core_fixture(&store)?;

    // 1. Create a workflow_run via CommandMutation -> data_workspace_id persisted in workflow_runs
    let ws_run_id = RunId::from_uuid(Uuid::from_u128(0x5501_0000_4000_8000_0000_0000_0000_0001));
    commit_m55_scoped_workflow_run(&store, &fx, ws_run_id)?;

    let persisted_run_ws: Option<String> = store.read_snapshot({
        let run_str = ws_run_id.to_string();
        move |conn, _| {
            Ok(conn.query_row(
                "SELECT data_workspace_id FROM workflow_runs WHERE run_id = ?1",
                [run_str],
                |r| r.get(0),
            )?)
        }
    })?;
    assert_eq!(persisted_run_ws.as_deref(), Some(ws_b_str.as_str()));

    // 2. Record supervision checkpoint -> inherits data_workspace_id = B
    let cp_commit = store.record_supervision_checkpoint(RecordSupervisionCheckpointRequest {
        command_id: cmd_id(902),
        request_id: req_id(902),
        actor_id: fx.actor_id.clone(),
        authority_generation: fx.authority,
        checkpoint_id: "cp-m55-ws-b".to_owned(),
        run_id: fx.run_id,
        step_id: fx.step_id,
        checkpoint_name: "guardport-approval".to_owned(),
        ordinal: 1,
        observation_status: SupervisionObservationStatus::Observed,
        safe_to_continue: true,
        effect_state: "waiting_human_approval".to_owned(),
        observation_evidence_id: None,
        supervisor_invocation_id: Some(fx.invocation_id),
    })?;
    assert_eq!(
        cp_commit.checkpoint.data_workspace_id.as_deref(),
        Some(ws_b_str.as_str())
    );

    // 3. Cross-workspace checkpoint resume: worker on B succeeds, worker on D is REJECTED fail-closed!
    let verified_b = store.verify_checkpoint_workspace_identity("cp-m55-ws-b", ws_b)?;
    assert_eq!(
        verified_b.data_workspace_id.as_deref(),
        Some(ws_b_str.as_str())
    );
    let denied_d = store.verify_checkpoint_workspace_identity("cp-m55-ws-b", ws_d);
    assert!(
        matches!(denied_d, Err(StoreError::ContractViolation { .. })),
        "checkpoint belonging to B must NEVER be resumed by worker started on D, got: {denied_d:?}"
    );

    // 4. Create report snapshot -> persists data_workspace_id = B
    let report =
        store.create_report_snapshot(unleash_store::reports::CreateReportSnapshotRequest {
            command_id: cmd_id(903),
            request_id: req_id(903),
            actor_id: fx.actor_id,
            authority_generation: fx.authority,
            project_id: Some(fx.project_id),
            subject_kind: "run".to_owned(),
            subject_id: ws_run_id.to_string(),
            boundary: unleash_store::reports::REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            format: unleash_store::reports::ReportFormat::Markdown,
            sections: vec!["outcome".to_owned()],
            created_by_principal_id: fx.principal_id,
        })?;
    assert_eq!(
        report.report.data_workspace_id.as_deref(),
        Some(ws_b_str.as_str())
    );

    store.shutdown()?;
    Ok(())
}
