// SPDX-License-Identifier: Apache-2.0
//! Suite de tests contractuels pour les 6 modules DTO fermés V1 (`crates/unleash-protocol/src/dto/`) :
//! - Aller-retour JSON strict (`from_json_str_strict`) sur les 6 domaines (148 opérations)
//! - Rejet systématique de tout champ inconnu (`#[serde(deny_unknown_fields)]`)
//! - Compatibilité exacte avec les charges utiles GUI/TUI et les contraintes du schéma v33
//!   (`effective_isolation_mode`, `capture_consistency`, `revision_policy`, états OAuth, zéro secret brut).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AgentId, AgentLevel, AgentState, BackupId, CompletionPolicy, DaemonMode,
    DataLocality, DiscoveryReceiptId, DraftId, EvidenceId, GoalId, GoalState, InvocationId,
    InvocationState, LeaseId, ManifestId, MissionId, MissionState, ModelPolicy, OperationId,
    ProcessId, ProcessRunUuid, ProjectId, ReceiptId, RegistryVersionId, RunId, SecretRef, Sequence,
    SessionId, Sha256Digest, StepId, StreamId, TaskId, TerminalId, WaitReason,
};
use unleash_protocol::dto::{
    AcceptStepPayload, AccountConnectionProjection, AccountConnectionState, AlertProjection,
    ApplyGuidedSetupPayload, ApprovalDecision, AssignDocumentScopePayload, AssignResourcePayload,
    AttachDiscoveryReceiptPayload, AutomationDataRevisionProjection, AutomationDataSource,
    AutomationDraftOrigin, AutomationDraftProjection, AutomationDraftState,
    AutomationEvaluationProjection, AutomationEvaluationState, AutomationMode,
    AutomationSummaryItem, AutomationVersionModeProjection, AutomationVersionProjection,
    BeginSecretImportPayload, BindRolePayload, BindRoleRef, BrowseResourcesQuery,
    BrowseResourcesResponse, CancelAccountConnectionPayload, CancelRunPayload, CaptureConsistency,
    ClaimProposition, ClaimSnapshotKind, ClaimSnapshotRef, ClaimSubjectRef, CompareContextsQuery,
    CompareContextsResponse, CompareReportsQuery, CompareReportsResponse, ConfigureWatchPayload,
    ConnectAccountPayload, ConnectorAccessMode, ConnectorAccountProjection, ConnectorAccountState,
    ConnectorAssignmentProjection, ConnectorClientProfile, ConnectorOwnerType,
    ConnectorProviderKind, ConnectorResourceProjection, ConnectorResourceSnapshotProjection,
    ConnectorWatchState, ContextDiffEntry, ContextManifestProjection, ConversationDetailResponse,
    ConversationMessageProjection, ConversationSummaryItem, CreateAutomationDraftPayload,
    CreateGoalPayload, CreateGuidedSetupDraftPayload, CreateReportSnapshotPayload,
    CreateRoleDraftPayload, CreateSkillDraftPayload, DecisionProjection,
    DeclassificationDecisionProjection, DeclassificationSourceRef, DependencyProjection,
    DependencyState, DeprecateAutomationVersionPayload, DeprecateRoleVersionPayload,
    DeprecateSkillVersionPayload, DiagnosticItem, DiagnosticSeverity, DisconnectAccountPayload,
    DiscoverTerminalsQuery, DiscoverTerminalsResponse, DiscoveryUseKind,
    DraftWorkflowFromIntentPayload, EvaluateAutomationDraftPayload, EvaluationReportProjection,
    EvaluationTargetCategory, ExactExpectationRef, ExportBundlePayload, ExportReportPayload,
    GetAccountConnectionQuery, GetActivitySnapshotQuery, GetActivitySnapshotResponse,
    GetAutomationDataRevisionQuery, GetAutomationDraftQuery, GetAutomationEvaluationQuery,
    GetAutomationVersionQuery, GetBindingQuery, GetClientCapabilitiesQuery,
    GetClientCapabilitiesResponse, GetConnectorAccountQuery, GetContextManifestQuery,
    GetConversationQuery, GetDecisionQuery, GetDependencyQuery, GetEvaluationReportQuery,
    GetGoalQuery, GetGuidedSetupDraftQuery, GetGuidedSetupValidationQuery, GetIntegrationQuery,
    GetIntegrationResponse, GetInvocationManifestQuery, GetMessageQuery, GetMissionQuery,
    GetOperationQuery, GetOperationResponse, GetOverviewQuery, GetOverviewResponse,
    GetProcessQuery, GetReportSnapshotQuery, GetResourceQuery, GetRoleDraftQuery,
    GetRoleVersionQuery, GetSecretReferenceStatusQuery, GetSecretReferenceStatusResponse,
    GetSetupPreviewQuery, GetSkillDraftQuery, GetSkillVersionQuery, GetSnapshotQuery,
    GetVersionDiffQuery, GetWorkflowSimulationQuery, GetWorkflowVersionQuery,
    GetWorkspaceDiffQuery, GetWorkspaceDiffResponse, GetWorkspaceQuery, GetWorktreeQuery,
    GetWorktreeResponse, GoalProjection, GuidedSetupDraftOverviewItem, GuidedSetupDraftProjection,
    GuidedSetupValidationProjection, GuidedSetupValidationStatus, GuidedTemplateProjection,
    ImportAutomationDataPayload, IntegrationPublicationProjection, IntegrationPublicationState,
    IntegrationReconciliationStatus, InterruptionTargetKind, InvocationListItem,
    InvocationManifestProjection, IsolationMode, JudgmentVerdict, KnowledgeEntryItem,
    LearnAutomationPayload, ListAgentsQuery, ListAgentsResponse, ListAlertsQuery,
    ListAlertsResponse, ListAssignmentsQuery, ListAssignmentsResponse, ListConnectorAccountsQuery,
    ListConnectorAccountsResponse, ListConversationsQuery, ListConversationsResponse,
    ListDecisionsQuery, ListDecisionsResponse, ListDependenciesQuery, ListDependenciesResponse,
    ListGoalsQuery, ListGoalsResponse, ListGuidedTemplatesQuery, ListGuidedTemplatesResponse,
    ListInvocationsQuery, ListInvocationsResponse, ListMissionsQuery, ListMissionsResponse,
    ListProcessesQuery, ListProcessesResponse, ListReportsQuery, ListReportsResponse,
    ListVersionUsagesQuery, ListVersionUsagesResponse, ListWorkflowsQuery, ListWorkflowsResponse,
    ListWorkspacesQuery, ListWorkspacesResponse, MessageAudience, MissionProjection,
    NormalizeWorkflowDraftPayload, ObservableClaimProposition, OverviewAlertSummary,
    OverviewTaskSummary, OwnerKind, PauseRunPayload, PreviewResourceQuery, PreviewResourceResponse,
    ProcessProjection, PublishAutomationVersionPayload, PublishIntegrationPayload,
    PublishRoleVersionPayload, PublishSkillVersionPayload, PublishedVersionState,
    ReadEvidenceQuery, ReadEvidenceResponse, ReassignmentDrainPolicy, RebuildIndexPayload,
    ReconcileActionOutcome, ReconcileActionPayload, RecordClaimPayload,
    RecordDeclassificationDecisionPayload, RecordGoalDecisionPayload, RecordJudgmentPayload,
    RecordMissionDecisionPayload, RecordObservationPayload, RefreshResourcePayload,
    RegistryDraftProjection, RegistrySearchItem, RegistrySearchResponse, RegistryVersionProjection,
    RemoteRevocationState, RemoveAssignmentPayload, RepairAutomationPayload, ReportDiffEntry,
    ReportFormat, ReportRowProjection, ReportSnapshotProjection, ReportSubjectRef,
    ReportSummaryItem, RequestAgentReassignmentPayload, RequestContextCompactionPayload,
    RequestCorrectionPayload, RequestDependencyPayload, RequestInterruptionPayload,
    RequestSkillEvaluationPayload, ResolveActionApprovalPayload, ResolveActionOutcomePayload,
    ResourceAccessState, RestoreBackupPayload, ResumeRecoveredInvocationPayload, ResumeRunPayload,
    ResumeSubjectPayload, RetireWorktreePayload, ReviseGoalPayload, ReviseMissionPayload,
    RevisionPolicy, RevocationScope, RevokeAutomationVersionPayload, RevokeRoleVersionPayload,
    RevokeSecretReferencePayload, RevokeSkillVersionPayload, RevokeSubjectPayload,
    RoleBindingProjection, RoleScopeRef, SaveAutomationDraftPayload, SaveGuidedSetupDraftPayload,
    SaveRoleDraftPayload, SaveSkillDraftPayload, ScopeKind, SearchAutomationsQuery,
    SearchAutomationsResponse, SearchConversationsQuery, SearchConversationsResponse,
    SearchEventsQuery, SearchEventsResponse, SearchKnowledgeQuery, SearchKnowledgeResponse,
    SearchResourcesQuery, SearchResourcesResponse, SearchRolesQuery, SearchSkillsQuery,
    SecretImportClientKind, SecretReferenceState, SecretReferenceStatusProjection,
    SendHumanMessagePayload, SetSecretReferencePayload, SetupPreviewProjection,
    SimulateWorkflowPayload, SnapshotConsistency, SourceSnapshotKind, SourceSnapshotProjection,
    StopProcessPayload, SuspendSubjectPayload, TerminalSummaryProjection,
    TestConnectorAccountPayload, TypedRef, ValidateAutomationDataPayload,
    ValidateAutomationDraftPayload, ValidateBackupPayload, ValidateGuidedSetupPayload,
    ValidateRolePayload, ValidateSkillPayload, VersionArtifactKind, VersionDiffEntry,
    VersionDiffResponse, VersionUsageItem, WorkflowListItem, WorkflowSimulationProjection,
    WorkflowSimulationStatus, WorkflowVersionProjection, WorkspaceDiffEntry, WorkspaceKind,
    WorkspaceProjection, WorkspaceState,
};
use unleash_protocol::{
    CreateRunPayload, CreateRunPurpose, CreateRunSource, GitObjectFormat, GitObjectId,
    OperationName, from_json_str_strict,
};

fn sample_digest() -> Sha256Digest {
    Sha256Digest::from_bytes(b"unleash-v1-dto-contract-fixture")
}

fn sample_oid() -> GitObjectId {
    GitObjectId::parse(GitObjectFormat::Sha1, &"a".repeat(40)).unwrap()
}

/// Vérifie l'aller-retour JSON strict et le rejet d'un champ inconnu pour tout DTO fermé.
fn assert_roundtrip_and_reject_unknown<T>(value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded = serde_json::to_string(value).expect("sérialisation JSON DTO");
    let decoded: T = from_json_str_strict(&encoded).expect("désérialisation stricte DTO");
    assert_eq!(&decoded, value, "aller-retour JSON exact requis");

    let mut obj: Value = serde_json::from_str(&encoded).expect("objet JSON valide");
    obj.as_object_mut()
        .expect("le DTO doit se sérialiser en objet JSON")
        .insert(String::from("__unknown_injected_field__"), json!(true));
    let tampered = serde_json::to_string(&obj).expect("sérialisation altérée");
    let err = from_json_str_strict::<T>(&tampered)
        .expect_err("#[serde(deny_unknown_fields)] doit rejeter tout champ inconnu");
    let msg = err.to_string();
    assert!(
        msg.contains("unknown field") || msg.contains("__unknown_injected_field__"),
        "Message d'erreur inattendu pour champ inconnu : {msg}"
    );
}

#[test]
fn domain_1_core_admin_13_operations_roundtrip_and_deny_unknown() {
    let pid = ProjectId::from_u128(1);
    let mid = MissionId::from_u128(2);
    let tid = TerminalId::from_u128(3);
    let proc_id = ProcessId::from_u128(4);
    let pru = ProcessRunUuid::from_u128(5);
    let lid = LeaseId::from_u128(6);
    let op_id = OperationId::from_u128(7);
    let rid = ReceiptId::from_u128(8);

    // 1. PublishIntegration
    assert_roundtrip_and_reject_unknown(&PublishIntegrationPayload {
        target_ref: String::from("refs/heads/feature/v1"),
        candidate_id: Some(String::from("cand-1")),
        candidate_revision: Some(2),
        repo_id: Some(String::from("repo-main")),
        expected_target_oid: Some(sample_oid()),
        lease_id: Some(lid.to_string()),
        lease_epoch: Some(1),
        scope_id: Some(String::from("scope-1")),
        reason: Some(String::from("Publication CAS")),
    });
    let pub_proj = IntegrationPublicationProjection {
        publication_id: String::from("pub-1"),
        candidate_id: String::from("cand-1"),
        candidate_revision: 2,
        project_id: pid,
        repo_id: String::from("repo-main"),
        target_ref: String::from("refs/heads/feature/v1"),
        action_id: String::from("act-1"),
        lease_id: lid.to_string(),
        lease_epoch: 1,
        scope_id: String::from("scope-1"),
        state: IntegrationPublicationState::Published,
        reconciliation_status: Some(IntegrationReconciliationStatus::EffectObserved),
        observed_old_oid: Some(sample_oid()),
        observed_new_oid: Some(sample_oid()),
        evidence_id: Some(String::from("ev-1")),
        revision: 3,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_001_000,
    };
    assert_roundtrip_and_reject_unknown(&pub_proj);

    // 2. RetireWorktree
    assert_roundtrip_and_reject_unknown(&RetireWorktreePayload {
        worktree_id: String::from("wt-1"),
        path: Some(String::from("/tmp/wt-1")),
        reason: Some(String::from("Nettoyage post-intégration")),
        retention_policy: Some(String::from("keep_branch")),
    });

    // 3. StopProcess
    assert_roundtrip_and_reject_unknown(&StopProcessPayload {
        terminal_id: Some(tid),
        process_id: Some(proc_id),
        process_run_uuid: Some(pru),
        lease_id: Some(lid),
        fence: Some(4),
        reason: Some(String::from("Arrêt contrôlé")),
        grace_timeout_ms: Some(5000),
    });

    // 4. RecordDeclassificationDecision
    let src = DeclassificationSourceRef {
        source_ref: String::from("doc:spec-1"),
        policy_before: String::from("restricted"),
        policy_after: String::from("approved_remote"),
    };
    assert_roundtrip_and_reject_unknown(&RecordDeclassificationDecisionPayload {
        sources: vec![src.clone()],
        transformation: String::from("redacted_summary"),
        destination: String::from("provider:anthropic"),
        content_digest: sample_digest(),
        scope: String::from("mission:m1"),
        valid_until_ms: Some(1_800_000_000_000),
        justification: String::from("Revue humaine explicite"),
    });
    assert_roundtrip_and_reject_unknown(&DeclassificationDecisionProjection {
        decision_id: String::from("decl-1"),
        project_id: Some(pid),
        sources: vec![src],
        transformation: String::from("redacted_summary"),
        destination: String::from("provider:anthropic"),
        content_digest: sample_digest(),
        scope: String::from("mission:m1"),
        valid_until_ms: Some(1_800_000_000_000),
        justification: String::from("Revue humaine explicite"),
        decided_by_actor: String::from("uid:501"),
        command_receipt_id: rid,
        created_at_ms: 1_700_000_000_000,
    });

    // 5. GetClientCapabilities (vérifie effective_isolation_mode)
    assert_roundtrip_and_reject_unknown(&GetClientCapabilitiesQuery {
        scope_kind: Some(ScopeKind::Global),
        scope_id: Some(String::from("global")),
    });
    let mut schemas = BTreeMap::new();
    schemas.insert(String::from("ipc"), String::from("unleash.ipc.v2"));
    assert_roundtrip_and_reject_unknown(&GetClientCapabilitiesResponse {
        protocol_version: String::from("unleash.ipc.v2"),
        catalog_revision: String::from("R7"),
        supported_operations: vec![OperationName::GetOverview, OperationName::CreateGoal],
        schema_versions: schemas,
        domains: vec![String::from("core"), String::from("workflows")],
        run_source_variants: vec![
            String::from("workflow_version"),
            String::from("automation_version"),
        ],
        workflow_profiles: vec![String::from("v1.2")],
        automation_modes: vec![String::from("replay"), String::from("supervised")],
        max_frame_bytes: 8_388_608,
        max_page_size: 100,
        effective_isolation_mode: IsolationMode::Strict,
        granted_capabilities: vec![String::from("query_state")],
    });

    // 6. GetOverview
    assert_roundtrip_and_reject_unknown(&GetOverviewQuery {
        page_size: Some(25),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetOverviewResponse {
        mode: DaemonMode::Ready,
        effective_isolation_mode: IsolationMode::Standard,
        projects_count: 1,
        active_goals_count: 2,
        active_missions_count: 3,
        active_runs_count: 1,
        active_slots: 1,
        configured_limit: 5,
        hard_max_limit: 50,
        tasks: vec![OverviewTaskSummary {
            task_id: String::from("task-1"),
            title: String::from("Vérifier contrats"),
            state: String::from("ready"),
            mission_id: Some(mid.to_string()),
        }],
        alerts: vec![OverviewAlertSummary {
            alert_id: String::from("al-1"),
            severity: String::from("warning"),
            title: String::from("Vigilance"),
            message: String::from("Action à réconcilier"),
            blocking: false,
        }],
        guided_setup_drafts: vec![GuidedSetupDraftOverviewItem {
            draft_id: String::from("gd-1"),
            name: String::from("CSV"),
            project_id: Some(pid),
            template_version_id: String::from("template.reconcile-csv@1"),
            state: String::from("draft"),
            revision: 1,
            saved_at_ms: 1_700_000_000_000,
        }],
        next_cursor: None,
    });

    // 7. GetOperation
    assert_roundtrip_and_reject_unknown(&GetOperationQuery {
        operation_id: op_id,
    });
    assert_roundtrip_and_reject_unknown(&GetOperationResponse {
        operation_id: op_id,
        operation_kind: String::from("backup"),
        state: String::from("running"),
        project_id: Some(pid),
        command_receipt_id: Some(rid),
        progress_percent: Some(50),
        result_ref: None,
        error_code: None,
        reason: None,
        revision: 2,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_005_000,
    });

    // 8. GetIntegration
    assert_roundtrip_and_reject_unknown(&GetIntegrationQuery {
        integration_id: Some(String::from("int-1")),
        candidate_id: Some(String::from("cand-1")),
        repo_id: Some(String::from("repo-main")),
    });
    assert_roundtrip_and_reject_unknown(&GetIntegrationResponse {
        integration_id: String::from("int-1"),
        candidate_id: String::from("cand-1"),
        project_id: pid,
        repo_id: String::from("repo-main"),
        target_ref: String::from("refs/heads/feature/v1"),
        state: String::from("published"),
        reconciliation_status: Some(IntegrationReconciliationStatus::EffectObserved),
        source_oid: Some(sample_oid()),
        old_oid: Some(sample_oid()),
        new_oid: Some(sample_oid()),
        evidence_id: Some(String::from("ev-1")),
        revision: 2,
        publications: vec![pub_proj],
    });

    // 9. GetWorkspaceDiff
    assert_roundtrip_and_reject_unknown(&GetWorkspaceDiffQuery {
        repo_id: Some(String::from("repo-main")),
        base_snapshot_id: Some(String::from("snap-1")),
        target_snapshot_id: Some(String::from("snap-2")),
        worktree_id: None,
        base_ref: None,
        target_ref: None,
        path: Some(String::from("src/lib.rs")),
        path_filters: Some(vec![String::from("src/")]),
        page_size: Some(50),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetWorkspaceDiffResponse {
        base_ref: String::from("snap-1"),
        target_ref: String::from("snap-2"),
        entries: vec![WorkspaceDiffEntry {
            path: String::from("src/lib.rs"),
            change_kind: String::from("modified"),
            old_digest: Some(sample_digest()),
            new_digest: Some(sample_digest()),
            hunks: vec![String::from("@@ -1 +1 @@")],
        }],
        lines: vec![String::from("+pub mod dto;")],
        truncated: false,
        next_cursor: None,
    });

    // 10. GetWorktree
    assert_roundtrip_and_reject_unknown(&GetWorktreeQuery {
        worktree_id: String::from("wt-1"),
        repo_id: Some(String::from("repo-main")),
    });
    assert_roundtrip_and_reject_unknown(&GetWorktreeResponse {
        worktree_id: String::from("wt-1"),
        project_id: pid,
        repo_id: String::from("repo-main"),
        canonical_path: String::from("/tmp/wt-1"),
        branch_ref: Some(String::from("refs/heads/unleash/wt-1")),
        head_oid: Some(sample_oid()),
        dirty: false,
        state: String::from("active"),
        active_processes: 0,
        revision: 1,
        created_at_ms: 1_700_000_000_000,
    });

    // 11. DiscoverTerminals
    assert_roundtrip_and_reject_unknown(&DiscoverTerminalsQuery {
        mission_id: Some(mid),
        agent_id: Some(AgentId::from_u128(13)),
        include_exited: Some(false),
        page_size: Some(20),
        opaque_cursor: None,
    });
    let default_filter = serde_json::from_value::<DiscoverTerminalsQuery>(json!({})).unwrap();
    assert_eq!(default_filter, DiscoverTerminalsQuery::default());
    let active_discovery = DiscoverTerminalsResponse {
        items: vec![TerminalSummaryProjection {
            terminal_id: tid.to_string(),
            process_id: proc_id.to_string(),
            process_run_uuid: pru.to_string(),
            mission_id: mid.to_string(),
            owner_agent_id: None,
            purpose_key: String::from("build"),
            rows: 24,
            cols: 80,
            lease_id: Some(lid.to_string()),
            resource_fence: 1,
            input_seq: 0,
            next_input_seq: 1,
            durable_log_seq: 0,
            state: String::from("ready"),
            control_revision: 1,
            cwd_canonical: String::from("/workspace"),
            worktree: Some(String::from("wt-1")),
        }],
        next_cursor: None,
    };
    assert_roundtrip_and_reject_unknown(&active_discovery);
    let mut without_lease = serde_json::to_value(&active_discovery).unwrap();
    without_lease
        .get_mut("items")
        .and_then(|items| items.get_mut(0))
        .and_then(Value::as_object_mut)
        .unwrap()
        .remove("lease_id");
    let observed: DiscoverTerminalsResponse =
        serde_json::from_value(without_lease.clone()).unwrap();
    assert_eq!(serde_json::to_value(&observed).unwrap(), without_lease);
    assert_roundtrip_and_reject_unknown(&observed);

    // 12 & 13. GetProcess & ListProcesses
    assert_roundtrip_and_reject_unknown(&GetProcessQuery {
        process_id: Some(proc_id.to_string()),
        terminal_id: Some(tid.to_string()),
        process_run_uuid: Some(pru),
    });
    let proc_proj = ProcessProjection {
        process_id: proc_id.to_string(),
        action_id: String::from("act-proc-1"),
        process_run_uuid: pru.to_string(),
        terminal_id: Some(tid.to_string()),
        authority_generation: String::from("00000000-0000-0000-0000-000000000001"),
        host_id: Some(String::from("host-1")),
        pid: Some(4242),
        pgid: Some(4242),
        identity_backend: String::from("linux_pidfd"),
        owner_uid: 1000,
        cwd_ref: String::from("/workspace"),
        cwd_canonical: String::from("/workspace"),
        worktree_id: Some(String::from("wt-1")),
        worktree: Some(String::from("wt-1")),
        state: String::from("live"),
        lease_id: Some(lid.to_string()),
        resource_fence: Some(2),
        next_input_seq: Some(1),
        control_revision: 1,
        revision: 1,
        last_observed_at_ms: 1_700_000_000_000,
        exit_code: None,
        exit_signal: None,
    };
    assert_roundtrip_and_reject_unknown(&proc_proj);
    assert_roundtrip_and_reject_unknown(&ListProcessesQuery {
        mission_id: Some(mid),
        worktree_id: None,
        state: Some(String::from("live")),
        page_size: Some(20),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListProcessesResponse {
        items: vec![proc_proj],
        next_cursor: None,
    });
}

#[test]
fn domain_2_missions_conv_33_operations_roundtrip_and_deny_unknown() {
    let pid = ProjectId::from_u128(10);
    let gid = GoalId::from_u128(11);
    let mid = MissionId::from_u128(12);
    let aid = AgentId::from_u128(13);
    let sid = SessionId::from_u128(14);
    let iid = InvocationId::from_u128(15);
    let man_id = ManifestId::from_u128(16);
    let rid = ReceiptId::from_u128(17);

    // 1..9 Commands
    assert_roundtrip_and_reject_unknown(&CreateGoalPayload {
        title: String::from("Stabiliser V1"),
        completion_policy: CompletionPolicy::Human,
        definition_ref: String::from("goal:v1"),
        owner_kind: Some(OwnerKind::User),
        owner_id: Some(String::from("uid:501")),
        criteria: vec![String::from("CI verte")],
        constraints: vec![String::from("Zéro secret")],
        priority: Some(1),
    });
    assert_roundtrip_and_reject_unknown(&ReviseGoalPayload {
        title: Some(String::from("Stabiliser V1.0")),
        definition_ref: None,
        completion_policy: Some(CompletionPolicy::Mechanical),
        criteria: Some(vec![String::from("Tests verts")]),
        constraints: None,
        priority: Some(2),
        reason: Some(String::from("Précision")),
    });
    assert_roundtrip_and_reject_unknown(&RecordGoalDecisionPayload {
        subject_id: Some(gid.to_string()),
        decision_id: Some(String::from("dec-goal-1")),
        criteria_revision: Some(2),
        owner_ref: Some(String::from("uid:501")),
        owner_epoch: Some(1),
        verdict: String::from("accept"),
        evidence_bundle_id: Some(String::from("bundle-1")),
        reviewed_revision: Some(2),
        reason: Some(String::from("Critères vérifiés")),
        confirmed_explicitly: Some(true),
    });
    assert_roundtrip_and_reject_unknown(&ReviseMissionPayload {
        title: Some(String::from("Mission révisée")),
        mandate: Some(String::from("Vérifier DTOs")),
        completion_policy: Some(CompletionPolicy::OwnerAgent),
        leader_agent_id: Some(aid),
        dependencies: Some(vec![String::from("dep-1")]),
        reason: Some(String::from("Ajustement")),
    });
    assert_roundtrip_and_reject_unknown(&RecordMissionDecisionPayload {
        subject_id: Some(mid.to_string()),
        decision_id: Some(String::from("dec-1")),
        criteria_revision: Some(3),
        owner_ref: Some(String::from("uid:501")),
        owner_epoch: Some(1),
        verdict: String::from("accept"),
        evidence_bundle_id: Some(String::from("bundle-2")),
        reviewed_revision: Some(3),
        reason: Some(String::from("Preuves complètes")),
        confirmed_explicitly: Some(true),
    });
    assert_roundtrip_and_reject_unknown(&RequestAgentReassignmentPayload {
        agent_id: Some(aid),
        destination_mission_id: Some(mid),
        destination_scope_id: Some(String::from("scope-b")),
        drain_policy: Some(ReassignmentDrainPolicy::SafePoint),
        reason: Some(String::from("Réaffectation contrôlée")),
    });
    assert_roundtrip_and_reject_unknown(&RequestInterruptionPayload {
        target_kind: Some(InterruptionTargetKind::Invocation),
        target_id: Some(iid.to_string()),
        agent_id: Some(aid),
        reason: Some(String::from("Arrêt explicite opérateur")),
    });
    assert_roundtrip_and_reject_unknown(&RequestContextCompactionPayload {
        session_id: Some(sid),
        manifest_id: Some(man_id),
        branch_id: Some(String::from("main")),
        strategy: Some(String::from("structured_summary")),
        target_token_budget: Some(32_000),
        reason: Some(String::from("Pression contexte")),
    });
    assert_roundtrip_and_reject_unknown(&SendHumanMessagePayload {
        assistant_request: None,
        conversation_id: Some(String::from("conv-1")),
        mission_id: Some(mid),
        recipient_agent_id: Some(aid),
        audience: Some(MessageAudience::N2Visible),
        body: String::from("Priorité sur les tests"),
        citations: vec![String::from("ev-1")],
        attachments: vec![TypedRef {
            kind: String::from("evidence"),
            id: String::from("ev-1"),
            version: None,
            digest: Some(sample_digest()),
        }],
    });

    // 10..13 Guided Setup Commands
    assert_roundtrip_and_reject_unknown(&CreateGuidedSetupDraftPayload {
        template_id: String::from("template.reconcile-csv"),
        template_version_id: Some(String::from("template.reconcile-csv@1")),
        template_digest: Some(sample_digest()),
        name: Some(String::from("Mon rapprochement")),
        goal: Some(String::from(
            "Rapprocher deux fichiers CSV sans appel modèle",
        )),
        completion_criteria: vec![String::from("0 écart non justifié")],
        sources: vec![String::from("data/a.csv"), String::from("data/b.csv")],
        parameters: None,
        mode: Some(String::from("forbidden")),
        model_policy: Some(ModelPolicy::Forbidden),
        provider_profile_ref: None,
        budget_micros: Some(0),
        policy_refs: vec![String::from("policy:default")],
    });
    assert_roundtrip_and_reject_unknown(&SaveGuidedSetupDraftPayload {
        name: Some(String::from("Mon rapprochement v2")),
        goal: None,
        completion_criteria: None,
        sources: None,
        parameters: None,
        mode: None,
        model_policy: None,
        provider_profile_ref: None,
        budget_micros: None,
        policy_refs: None,
    });
    assert_roundtrip_and_reject_unknown(&ValidateGuidedSetupPayload {
        draft_id: Some(String::from("gd-1")),
        template_id: Some(String::from("template.reconcile-csv")),
        template_version_id: None,
        catalogue_digest: Some(sample_digest()),
    });
    assert_roundtrip_and_reject_unknown(&ApplyGuidedSetupPayload {
        draft_id: Some(String::from("gd-1")),
        template_id: Some(String::from("template.reconcile-csv")),
        draft_revision: Some(2),
        content_hash: Some(sample_digest()),
        validation_id: Some(String::from("val-1")),
        preview_digest: Some(sample_digest()),
        model_policy: Some(String::from("forbidden")),
        mandate_ref: Some(String::from("mandate-1")),
    });

    // 14..17 Context & Invocations Queries
    assert_roundtrip_and_reject_unknown(&CompareContextsQuery {
        left_manifest_id: man_id,
        right_manifest_id: ManifestId::from_u128(18),
        page_size: Some(50),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&CompareContextsResponse {
        left_manifest_id: man_id,
        right_manifest_id: ManifestId::from_u128(18),
        entries: vec![ContextDiffEntry {
            section: String::from("system"),
            change_kind: String::from("modified"),
            left_digest: Some(sample_digest()),
            right_digest: Some(sample_digest()),
            summary: String::from("Compaction appliquée"),
        }],
        missing_sections: Vec::new(),
        truncated: false,
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetContextManifestQuery {
        manifest_id: Some(man_id),
        session_id: Some(sid),
        invocation_id: Some(iid),
    });
    assert_roundtrip_and_reject_unknown(&ContextManifestProjection {
        manifest_id: man_id.to_string(),
        session_id: sid.to_string(),
        parent_manifest_id: None,
        base_session_revision: 1,
        content_hash: sample_digest(),
        schema_version: 1,
        availability: String::from("available"),
        transmission_state: String::from("not_transmitted"),
        selection: String::from("full"),
        declassification_refs: Vec::new(),
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&GetInvocationManifestQuery {
        invocation_id: Some(iid),
        model_call_id: None,
        manifest_id: None,
    });
    assert_roundtrip_and_reject_unknown(&InvocationManifestProjection {
        manifest_id: man_id.to_string(),
        model_call_id: String::from("mc-1"),
        invocation_id: Some(iid.to_string()),
        manifest_kind: String::from("request"),
        ordinal: 1,
        context_manifest_id: Some(man_id.to_string()),
        provider_id: String::from("local-ollama"),
        resolved_model_id: String::from("qwen2.5"),
        capabilities_hash: String::from("cap-hash"),
        allowed_model_policy_hash: String::from("pol-hash"),
        request_payload_hash: String::from("req-hash"),
        usage_object_hash: None,
        result_object_hash: None,
        content_object_hash: sample_digest().as_prefixed_str(),
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&ListInvocationsQuery {
        agent_id: Some(aid),
        mission_id: Some(mid),
        run_id: Some(RunId::from_u128(19)),
        state: Some(InvocationState::Running),
        page_size: Some(25),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListInvocationsResponse {
        items: vec![InvocationListItem {
            invocation_id: iid,
            agent_id: aid,
            session_id: sid,
            task_id: Some(TaskId::from_u128(20)),
            run_id: Some(RunId::from_u128(19)),
            step_id: Some(StepId::from_u128(21)),
            attempt: 1,
            state: InvocationState::WaitingDurable,
            wait_reason: Some(WaitReason::WaitingOwner),
            revision: 2,
            created_at_ms: 1_700_000_000_000,
        }],
        next_cursor: None,
    });

    // 18..29 Goals, Missions, Agents, Alerts, Decisions, Conversations
    assert_roundtrip_and_reject_unknown(&GetGoalQuery { goal_id: gid });
    let goal = GoalProjection {
        goal_id: gid,
        project_id: pid,
        title: String::from("Goal V1"),
        owner_kind: OwnerKind::User,
        owner_ref: String::from("uid:501"),
        owner_epoch: 1,
        completion_policy: CompletionPolicy::Human,
        state: GoalState::Active,
        definition_ref: String::from("goal:v1"),
        revision: 1,
        created_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&goal);
    assert_roundtrip_and_reject_unknown(&ListGoalsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListGoalsResponse {
        items: vec![goal],
        next_cursor: None,
    });

    assert_roundtrip_and_reject_unknown(&GetMissionQuery { mission_id: mid });
    let mission = MissionProjection {
        mission_id: mid,
        goal_id: Some(gid),
        project_id: pid,
        title: String::from("Mission V1"),
        owner_kind: OwnerKind::User,
        owner_ref: String::from("uid:501"),
        owner_epoch: 1,
        completion_policy: CompletionPolicy::Mechanical,
        leader_agent_id: Some(aid),
        worktree_id: None,
        state: MissionState::Active,
        revision: 2,
    };
    assert_roundtrip_and_reject_unknown(&mission);
    assert_roundtrip_and_reject_unknown(&ListMissionsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListMissionsResponse {
        items: vec![mission],
        next_cursor: None,
    });

    assert_roundtrip_and_reject_unknown(&ListAgentsQuery {
        state: Some(AgentState::Active),
        level: Some(AgentLevel::N),
        page_size: Some(20),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListAgentsResponse {
        items: vec![unleash_protocol::dto::AgentSummaryItem {
            role_version_id: None,
            governance: unleash_protocol::agent_governance::AgentGovernanceProjection {
                scope_kind: unleash_protocol::dto::ScopeKind::Project,
                scope_id: pid.to_string(),
                status: unleash_protocol::agent_governance::AgentGovernanceStatus::Active,
                revision: 0,
                reason: None,
                guard_propagation_state: None,
            },
            global_governance: None,
            agent_id: aid,
            level: AgentLevel::N,
            organization_parent_id: None,
            project_id: Some(pid),
            state: AgentState::Active,
            revision: 1,
        }],
        next_cursor: None,
    });

    assert_roundtrip_and_reject_unknown(&ListAlertsQuery {
        state: Some(String::from("active")),
        severity: Some(String::from("blocking")),
        blocking_only: Some(true),
        page_size: Some(20),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListAlertsResponse {
        items: vec![AlertProjection {
            alert_id: String::from("alert-1"),
            kind: String::from("outcome_unknown"),
            severity: String::from("blocking"),
            state: String::from("active"),
            blocking: true,
            project_id: Some(pid),
            subject_kind: String::from("action"),
            subject_id: String::from("act-1"),
            title: String::from("Réconciliation requise"),
            message: String::from("Action en issue inconnue"),
            reason_code: Some(String::from("OUTCOME_UNKNOWN")),
            evidence_ref: None,
            allowed_operations: vec![String::from("ReconcileAction")],
            revision: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            resolved_at_ms: None,
        }],
        next_cursor: None,
    });

    assert_roundtrip_and_reject_unknown(&GetDecisionQuery {
        decision_id: String::from("dec-1"),
    });
    let decision = DecisionProjection {
        decision_id: String::from("dec-1"),
        decision_kind: String::from("mission_decision"),
        project_id: Some(pid),
        subject_kind: String::from("mission"),
        subject_id: mid.to_string(),
        title: String::from("Clôture mission"),
        verdict: String::from("succeeded"),
        status: String::from("recorded"),
        owner_epoch: Some(1),
        reviewed_revision: 2,
        evidence_bundle_id: None,
        reason: String::from("OK"),
        decided_by_principal_id: String::from("pr-1"),
        command_receipt_id: rid,
        revision: 1,
        created_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&decision);
    assert_roundtrip_and_reject_unknown(&ListDecisionsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListDecisionsResponse {
        items: vec![decision],
        next_cursor: None,
    });

    let conv = ConversationSummaryItem {
        conversation_id: String::from("conv-1"),
        project_id: Some(pid),
        mission_id: Some(mid),
        subject_kind: String::from("mission"),
        subject_id: mid.to_string(),
        title: String::from("Fil principal"),
        last_message_preview: String::from("Bonjour"),
        participants: vec![String::from("uid:501")],
        state: String::from("open"),
        revision: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_001_000,
    };
    let msg = ConversationMessageProjection {
        message_id: String::from("msg-1"),
        conversation_id: String::from("conv-1"),
        author: String::from("uid:501"),
        recipient_agent_id: Some(aid),
        audience: MessageAudience::Mission,
        body: String::from("Bonjour"),
        attachments: Vec::new(),
        visible_to_n2: true,
        needs_processing: false,
        scheduled_invocation_id: None,
        command_receipt_id: Some(rid),
        created_at_ms: 1_700_000_000_500,
    };
    assert_roundtrip_and_reject_unknown(&GetConversationQuery {
        conversation_id: String::from("conv-1"),
        page_size: Some(50),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ConversationDetailResponse {
        assistant_turns: Vec::new(),
        conversation: conv.clone(),
        messages: vec![msg.clone()],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListConversationsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListConversationsResponse {
        items: vec![conv.clone()],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchConversationsQuery {
        query: Some(String::from("Bonjour")),
        mission_id: Some(mid),
        page_size: Some(10),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchConversationsResponse {
        items: vec![conv],
        matching_messages: vec![msg.clone()],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetMessageQuery {
        message_id: String::from("msg-1"),
        conversation_id: Some(String::from("conv-1")),
    });
    assert_roundtrip_and_reject_unknown(&msg);

    // 30..33 Guided Setup Queries
    assert_roundtrip_and_reject_unknown(&ListGuidedTemplatesQuery::default());
    assert_roundtrip_and_reject_unknown(&ListGuidedTemplatesResponse {
        items: vec![GuidedTemplateProjection {
            template_id: String::from("template.reconcile-csv"),
            version: 1,
            digest: sample_digest(),
            label: String::from("Rapprocher deux exports CSV"),
            description: String::from("Sans dépôt ni agent"),
            mode: String::from("forbidden"),
            status: String::from("ready"),
            scope_kind: ScopeKind::Global,
            prerequisites: Vec::new(),
            required_sources: vec![String::from("csv")],
            target_ref: None,
            recommended: true,
        }],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetGuidedSetupDraftQuery {
        draft_id: String::from("gd-1"),
        revision: Some(1),
    });
    assert_roundtrip_and_reject_unknown(&GuidedSetupDraftProjection {
        draft_id: String::from("gd-1"),
        name: String::from("CSV"),
        project_id: Some(pid),
        template_version_id: String::from("template.reconcile-csv@1"),
        content_hash: sample_digest(),
        state: String::from("draft"),
        revision: 1,
        validation_receipt_id: None,
        preview_hash: Some(sample_digest()),
        applied_receipt_id: None,
        created_by_actor: String::from("uid:501"),
        created_at_ms: 1_700_000_000_000,
        saved_at_ms: 1_700_000_000_000,
        goal: Some(String::from("Rapprocher ventes et factures")),
        completion_criteria: Some(vec![String::from("0 écart non expliqué")]),
        sources: Some(vec![
            String::from("ventes.csv"),
            String::from("factures.csv"),
        ]),
        parameters: Some(serde_json::json!({ "delimiter": "," })),
        model_policy: Some(String::from("forbidden")),
        provider_profile_ref: None,
        budget_micros: None,
        policy_refs: Some(vec![String::from("policy.default")]),
    });
    assert_roundtrip_and_reject_unknown(&GetGuidedSetupValidationQuery {
        validation_id: Some(String::from("val-1")),
        draft_id: Some(String::from("gd-1")),
        draft_revision: Some(1),
    });
    assert_roundtrip_and_reject_unknown(&GuidedSetupValidationProjection {
        validation_id: String::from("val-1"),
        draft_id: String::from("gd-1"),
        draft_revision: 1,
        content_hash: sample_digest(),
        template_version_id: String::from("template.reconcile-csv@1"),
        catalogue_digest: sample_digest(),
        status: GuidedSetupValidationStatus::Valid,
        diagnostics: vec![DiagnosticItem {
            path: String::from("$.sources"),
            code: String::from("OK"),
            message: String::from("Sources cohérentes"),
            severity: DiagnosticSeverity::Info,
            source_ref: None,
            suggestion: None,
        }],
        missing_prerequisites: Vec::new(),
        preview_digest: sample_digest(),
        command_receipt_id: rid,
        validated_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&GetSetupPreviewQuery {
        draft_id: Some(String::from("gd-1")),
        template_id: Some(String::from("template.reconcile-csv")),
        draft_revision: Some(1),
    });
    assert_roundtrip_and_reject_unknown(&SetupPreviewProjection {
        draft_id: String::from("gd-1"),
        template_id: String::from("template.reconcile-csv"),
        preview_digest: sample_digest(),
        source_mode: String::from("replay"),
        steps: vec![String::from("parse"), String::from("diff")],
        owner_ref: String::from("uid:501"),
        agents_required: false,
        selected_sources: vec![String::from("data/input.csv")],
        locality: Some(DataLocality::LocalOnly),
        estimated_budget_micros: Some(0),
        potential_effects: Vec::new(),
        covered_permissions: vec![String::from("fs.read")],
        missing_permissions: Vec::new(),
        input_refs: Vec::new(),
        unknown_or_stale_items: Vec::new(),
    });
}

#[test]
fn domain_3_workflows_auto_29_operations_roundtrip_and_deny_unknown() {
    let pid = ProjectId::from_u128(30);
    let run_id = RunId::from_u128(31);
    let step_id = StepId::from_u128(32);
    let draft_id = DraftId::from_u128(33);
    let reg_ver = RegistryVersionId::from_u128(34);
    let ev_id = EvidenceId::from_u128(35);
    let rid = ReceiptId::from_u128(36);

    // 1..20 Commands
    assert_roundtrip_and_reject_unknown(&AcceptStepPayload {
        run_id: Some(run_id),
        step_id: Some(step_id),
        step_attempt: Some(1),
        evidence_ids: vec![ev_id],
        reason: Some(String::from("Validation humaine explicite")),
    });
    assert_roundtrip_and_reject_unknown(&BindRolePayload {
        run_id: Some(run_id.to_string()),
        slot_id: String::from("verifier"),
        role_ref: Some(BindRoleRef {
            id: String::from("role.repository.verifier"),
            version: 2,
            scope: RoleScopeRef {
                kind: ScopeKind::Repository,
                owner_id: String::from("repo-ovpt-fixture"),
            },
        }),
        role_version_id: Some(reg_ver),
        skill_version_ids: vec![reg_ver],
        discovery_receipt_id: Some(String::from("discovery-roles-12")),
        justification: Some(String::from("Version adaptée")),
        evidence_bundle_id: Some(String::from("evidence-role-fit-12")),
        bound_versions_hash: Some(sample_digest()),
        reason: None,
    });
    assert_roundtrip_and_reject_unknown(&CancelRunPayload {
        run_id: Some(run_id),
        reason: Some(String::from("Annulation opérateur")),
    });
    assert_roundtrip_and_reject_unknown(&PauseRunPayload {
        run_id: Some(run_id),
        reason: Some(String::from("Pause")),
    });
    assert_roundtrip_and_reject_unknown(&ResumeRunPayload {
        run_id: Some(run_id),
        reason: Some(String::from("Reprise")),
    });
    assert_roundtrip_and_reject_unknown(&RequestCorrectionPayload {
        run_id: Some(run_id),
        step_id: Some(step_id),
        checkpoint_id: Some(String::from("cp-1")),
        instructions: String::from("Corriger la colonne date"),
        evidence_ids: vec![ev_id],
        reason: Some(String::from("Format inattendu")),
    });
    assert_roundtrip_and_reject_unknown(&DraftWorkflowFromIntentPayload {
        intent_id: Some(String::from("int-1")),
        intent_text: String::from("Compiler puis tester"),
        provider_profile_ref: Some(String::from("prof-1")),
        budget_micros: Some(500_000),
        target_workflow_id: Some(String::from("wf.ci")),
    });
    assert_roundtrip_and_reject_unknown(&NormalizeWorkflowDraftPayload {
        draft_id: Some(draft_id),
        draft_revision: Some(2),
    });
    assert_roundtrip_and_reject_unknown(&SimulateWorkflowPayload {
        draft_id: Some(draft_id),
        workflow_version_id: None,
        validation_report_id: Some(String::from("vr-1")),
        scenario_name: Some(String::from("nominal")),
        seed: Some(42),
        max_paths: Some(16),
        fixtures: None,
    });
    assert_roundtrip_and_reject_unknown(&CreateAutomationDraftPayload {
        entry_id: String::from("auto.csv"),
        origin_kind: Some(AutomationDraftOrigin::Manual),
        source_automation_version_id: None,
        source_run_id: None,
        discovery_receipt_id: None,
        supported_modes: vec![AutomationMode::Replay, AutomationMode::Supervised],
        content: Some(String::from("schema_version: 1.2")),
    });
    assert_roundtrip_and_reject_unknown(&SaveAutomationDraftPayload {
        content: Some(String::from("schema_version: 1.2\nsteps: []")),
        supported_modes: Some(vec![AutomationMode::Replay]),
        reason: Some(String::from("Édition brouillon")),
    });
    assert_roundtrip_and_reject_unknown(&LearnAutomationPayload {
        draft_id: Some(String::from("ad-1")),
        draft_revision: Some(1),
        target_ref: String::from("https://fixture.local/portal"),
        provenance_ref: Some(String::from("manual")),
        model_policy: ModelPolicy::AllowedBounded,
        provider_profile_ref: Some(String::from("prof-1")),
        budget_micros: Some(2_000_000),
        max_steps: Some(20),
    });
    assert_roundtrip_and_reject_unknown(&ValidateAutomationDraftPayload {
        draft_id: Some(String::from("ad-1")),
        draft_revision: Some(2),
        catalogue_snapshot_ref: None,
    });
    assert_roundtrip_and_reject_unknown(&EvaluateAutomationDraftPayload {
        draft_id: Some(String::from("ad-1")),
        template_id: Some(String::from("tpl-csv-replay")),
        draft_revision: Some(2),
        data_revision_id: Some(String::from("dr-1")),
        automation_mode: Some(AutomationMode::Replay),
        model_policy: Some(ModelPolicy::Forbidden),
        target: EvaluationTargetCategory::Fixture,
        target_ref: Some(String::from("fixture://csv")),
        dry_run: Some(true),
        explicit_real_target_confirmed: Some(false),
        oracles: vec![String::from("row_count_eq")],
        budget_micros: Some(0),
        seed: Some(7),
    });
    assert_roundtrip_and_reject_unknown(&PublishAutomationVersionPayload {
        draft_id: Some(String::from("ad-1")),
        draft_revision: Some(2),
        validation_report_id: Some(String::from("vr-1")),
        evaluation_id: Some(String::from("eval-1")),
        expected_previous_version: Some(0),
        release_notes: Some(String::from("Première publication")),
    });
    assert_roundtrip_and_reject_unknown(&AutomationDataSource::ProjectFile {
        path: String::from("data/input.csv"),
    });
    assert_roundtrip_and_reject_unknown(&AutomationDataSource::ClientUpload {
        byte_length: 4096,
        sha256: sample_digest(),
    });
    assert_roundtrip_and_reject_unknown(&AutomationDataSource::ResourceRef {
        resource_ref: String::from("connector:gdrive:file-123"),
        snapshot_id: Some(String::from("csnap-1")),
    });
    assert_roundtrip_and_reject_unknown(&ImportAutomationDataPayload {
        source: AutomationDataSource::ProjectFile {
            path: String::from("data/input.csv"),
        },
        source_binding_id: Some(String::from("sb-1")),
        parent_data_revision_ref: Some(String::from("dr-0")),
        correction_provenance_ref: Some(String::from("corr-manual-1")),
        schema_ref: Some(String::from("schema:csv.v1")),
        parser_profile: Some(String::from("rfc4180")),
        max_rows: Some(10_000),
    });
    assert_roundtrip_and_reject_unknown(&ValidateAutomationDataPayload {
        data_revision_id: String::from("dr-1"),
        automation_version_id: String::from("av-1"),
        automation_mode: AutomationMode::Replay,
        parameters: None,
    });
    assert_roundtrip_and_reject_unknown(&RepairAutomationPayload {
        source_automation_version_id: Some(String::from("av-1")),
        source_report_id: Some(String::from("rep-1")),
        source_run_id: Some(run_id),
        incident_evidence_ids: vec![ev_id],
        mandate_ref: Some(String::from("mandate-repair")),
        scope: Some(String::from("selector")),
        budget_micros: Some(1_000_000),
        reason: Some(String::from("Sélecteur DOM modifié")),
    });
    assert_roundtrip_and_reject_unknown(&DeprecateAutomationVersionPayload {
        automation_version_id: Some(String::from("av-1")),
        reason: String::from("Remplacé par v2"),
        replacement_version_id: Some(String::from("av-2")),
    });
    assert_roundtrip_and_reject_unknown(&RevokeAutomationVersionPayload {
        automation_version_id: Some(String::from("av-1")),
        reason: String::from("Contrat révoqué"),
        revocation_policy: Some(String::from("drain_active_runs")),
    });

    // 21..29 Queries
    assert_roundtrip_and_reject_unknown(&GetBindingQuery {
        run_id,
        slot_id: String::from("verifier"),
    });
    assert_roundtrip_and_reject_unknown(&RoleBindingProjection {
        run_id,
        slot_id: String::from("verifier"),
        bound_versions_hash: sample_digest().as_prefixed_str(),
        bound_event_id: String::from("ev-bind-1"),
        state: String::from("bound"),
    });
    assert_roundtrip_and_reject_unknown(&GetWorkflowVersionQuery {
        workflow_version_id: Some(String::from("wv-1")),
        workflow_id: None,
        version: None,
    });
    assert_roundtrip_and_reject_unknown(&WorkflowVersionProjection {
        workflow_version_id: String::from("wv-1"),
        workflow_id: String::from("wf.feature"),
        version: 1,
        schema_version: 2,
        visibility: String::from("published"),
        content_hash: sample_digest(),
        validation_report_id: Some(String::from("vr-1")),
        publication_project_id: Some(pid),
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&ListWorkflowsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListWorkflowsResponse {
        items: vec![WorkflowListItem {
            workflow_id: String::from("wf.feature"),
            workflow_version_id: String::from("wv-1"),
            version: 1,
            status: String::from("published"),
            digest: sample_digest(),
        }],
        next_cursor: None,
        action_catalogue: None,
    });
    assert_roundtrip_and_reject_unknown(&GetWorkflowSimulationQuery {
        simulation_id: Some(String::from("sim-1")),
        draft_id: None,
    });
    assert_roundtrip_and_reject_unknown(&WorkflowSimulationProjection {
        simulation_id: String::from("sim-1"),
        project_id: pid,
        draft_id: Some(draft_id.to_string()),
        workflow_version_id: None,
        validation_report_id: Some(String::from("vr-1")),
        source_digest: sample_digest(),
        scenario_name: String::from("nominal"),
        fixture_seed: 42,
        max_paths: 16,
        explored_paths_count: 3,
        unexplored_branches: Vec::new(),
        assumptions: serde_json::Map::new(),
        trace: json!([]),
        limitations: vec![String::from("aucun outil réel exécuté")],
        result_status: WorkflowSimulationStatus::Completed,
        command_receipt_id: rid,
        created_by_actor: String::from("uid:501"),
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&GetAutomationDataRevisionQuery {
        data_revision_id: Some(String::from("dr-1")),
        source_binding_id: None,
    });
    assert_roundtrip_and_reject_unknown(&AutomationDataRevisionProjection {
        data_revision_id: String::from("dr-1"),
        source_binding_id: String::from("sb-1"),
        parent_data_revision_id: None,
        correction_provenance_ref: None,
        schema_hash: String::from("sh-1"),
        parser_profile_hash: String::from("ph-1"),
        content_hash: sample_digest(),
        row_count: 120,
        validation_receipt_id: rid,
        validation_report_id: None,
        validation_report: None,
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&GetAutomationDraftQuery {
        draft_id: String::from("ad-1"),
        revision: Some(1),
    });
    assert_roundtrip_and_reject_unknown(&AutomationDraftProjection {
        draft_id: String::from("ad-1"),
        project_id: pid,
        entry_id: String::from("auto.csv"),
        origin_kind: AutomationDraftOrigin::Manual,
        source_automation_version_id: None,
        source_run_id: None,
        discovery_receipt_id: None,
        design_invocation_id: None,
        content_hash: sample_digest(),
        supported_modes: vec![AutomationMode::Replay],
        validation_report_id: None,
        state: AutomationDraftState::Draft,
        revision: 1,
        created_by_principal_id: String::from("pr-1"),
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&GetAutomationEvaluationQuery {
        evaluation_id: Some(String::from("eval-1")),
        draft_id: None,
    });
    assert_roundtrip_and_reject_unknown(&AutomationEvaluationProjection {
        evaluation_id: String::from("eval-1"),
        draft_id: String::from("ad-1"),
        draft_revision: 1,
        candidate_content_hash: sample_digest(),
        qualification_workflow_version_id: String::from("wv-qual-1"),
        evaluation_run_id: run_id,
        data_revision_id: Some(String::from("dr-1")),
        automation_mode: AutomationMode::Replay,
        model_policy: ModelPolicy::Forbidden,
        target_category: EvaluationTargetCategory::Fixture,
        target_ref: String::from("fixture://csv"),
        evaluation_report_id: None,
        model_dispatch_count: 0,
        model_denied_attempt_count: 0,
        state: AutomationEvaluationState::Passed,
        limitations: Vec::new(),
        command_receipt_id: rid,
        revision: 2,
        created_at_ms: 1_700_000_000_000,
        completed_at_ms: Some(1_700_000_010_000),
    });
    assert_roundtrip_and_reject_unknown(&GetAutomationVersionQuery {
        automation_version_id: Some(String::from("av-1")),
        entry_id: None,
        version: None,
    });
    assert_roundtrip_and_reject_unknown(&AutomationVersionProjection {
        automation_version_id: String::from("av-1"),
        registry_version_id: reg_ver,
        parameter_schema_hash: String::from("ps-1"),
        content_hash: sample_digest(),
        modes: vec![AutomationVersionModeProjection {
            automation_mode: AutomationMode::Replay,
            workflow_version_id: String::from("wv-1"),
            model_policy: ModelPolicy::Forbidden,
            driver_manifest_hash: sample_digest(),
            contract_manifest_hash: sample_digest(),
        }],
    });
    assert_roundtrip_and_reject_unknown(&SearchAutomationsQuery {
        query: None,
        scope_kind: Some(ScopeKind::Project),
        mode: Some(AutomationMode::Replay),
        status: Some(String::from("published")),
        page_size: Some(20),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchAutomationsResponse {
        items: vec![AutomationSummaryItem {
            automation_id: String::from("auto.csv"),
            version: 1,
            mode: AutomationMode::Replay,
            model_policy: ModelPolicy::Forbidden,
            status: String::from("published"),
        }],
        next_cursor: None,
    });
}

#[test]
fn domain_4_skills_reports_43_operations_roundtrip_and_deny_unknown() {
    let pid = ProjectId::from_u128(40);
    let m1 = MissionId::from_u128(41);
    let m2 = MissionId::from_u128(42);
    let reg_ver = RegistryVersionId::from_u128(43);
    let disc_id = DiscoveryReceiptId::from_u128(44);
    let ev_id = EvidenceId::from_u128(45);
    let act_id = ActionId::from_u128(46);
    let run_id = RunId::from_u128(47);
    let rid = ReceiptId::from_u128(48);
    let stream_id = StreamId::from_u128(49);

    // 1..18 Roles & Skills
    assert_roundtrip_and_reject_unknown(&CreateRoleDraftPayload {
        role_id: String::from("role.verifier"),
        scope_kind: Some(ScopeKind::Project),
        scope_owner_key: Some(pid.to_string()),
        skills: vec![String::from("skill.rust")],
        content: Some(String::from("role body")),
        provenance_ref: None,
        discovery_receipt_id: Some(disc_id),
    });
    assert_roundtrip_and_reject_unknown(&SaveRoleDraftPayload {
        role_id: Some(String::from("role.verifier")),
        skills: Some(vec![String::from("skill.rust")]),
        content: Some(String::from("updated")),
        reason: None,
    });
    assert_roundtrip_and_reject_unknown(&ValidateRolePayload {
        draft_id: Some(String::from("rd-1")),
        artifact_id: Some(String::from("role.verifier")),
        version: Some(String::from("1")),
        contract_profile: Some(String::from("v1")),
    });
    assert_roundtrip_and_reject_unknown(&PublishRoleVersionPayload {
        draft_id: Some(String::from("rd-1")),
        artifact_id: None,
        version: None,
        content_digest: Some(sample_digest()),
        evaluation_report_id: Some(String::from("er-1")),
        discovery_receipt_id: Some(disc_id),
        scope_kind: Some(ScopeKind::Project),
        reason: Some(String::from("Publication")),
    });
    assert_roundtrip_and_reject_unknown(&DeprecateRoleVersionPayload {
        registry_version_id: Some(reg_ver),
        artifact_id: None,
        version: None,
        reason: Some(String::from("Obsolète")),
        replacement_version_id: None,
    });
    assert_roundtrip_and_reject_unknown(&RevokeRoleVersionPayload {
        registry_version_id: Some(reg_ver),
        artifact_id: None,
        version: None,
        reason: Some(String::from("Sécurité")),
        revocation_policy: Some(String::from("block_new_runs")),
    });
    assert_roundtrip_and_reject_unknown(&GetRoleDraftQuery {
        draft_id: String::from("rd-1"),
    });
    assert_roundtrip_and_reject_unknown(&GetRoleVersionQuery {
        registry_version_id: Some(reg_ver),
        role_id: None,
        version: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchRolesQuery::default());

    assert_roundtrip_and_reject_unknown(&CreateSkillDraftPayload {
        skill_id: String::from("skill.rust"),
        scope_kind: Some(ScopeKind::Project),
        scope_owner_key: None,
        content: String::from("Instructions skill"),
        contract_ref: Some(String::from("contract.v1")),
        provenance_ref: None,
        discovery_receipt_id: Some(disc_id),
    });
    assert_roundtrip_and_reject_unknown(&SaveSkillDraftPayload {
        skill_id: Some(String::from("skill.rust")),
        content: Some(String::from("Instructions v2")),
        contract_ref: None,
        reason: None,
    });
    assert_roundtrip_and_reject_unknown(&ValidateSkillPayload::default());
    assert_roundtrip_and_reject_unknown(&PublishSkillVersionPayload::default());
    assert_roundtrip_and_reject_unknown(&DeprecateSkillVersionPayload {
        registry_version_id: None,
        artifact_id: Some(String::from("skill.rust")),
        version: Some(String::from("1")),
        reason: Some(String::from("Remplacé")),
        replacement_version_id: None,
    });
    assert_roundtrip_and_reject_unknown(&RevokeSkillVersionPayload {
        registry_version_id: None,
        artifact_id: Some(String::from("skill.rust")),
        version: Some(String::from("1")),
        reason: Some(String::from("Révocation contrat")),
        revocation_policy: None,
    });
    assert_roundtrip_and_reject_unknown(&GetSkillDraftQuery {
        draft_id: String::from("sd-1"),
    });
    assert_roundtrip_and_reject_unknown(&GetSkillVersionQuery {
        registry_version_id: Some(reg_ver),
        skill_id: None,
        version: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchSkillsQuery::default());

    assert_roundtrip_and_reject_unknown(&RegistryDraftProjection {
        draft_id: String::from("sd-1"),
        entry_kind: String::from("skill"),
        scope_kind: ScopeKind::Project,
        namespace: pid.to_string(),
        entry_id: String::from("skill.rust"),
        content_hash: sample_digest(),
        content: Some(String::from("body")),
        validation_report_id: None,
        revision: 1,
    });
    assert_roundtrip_and_reject_unknown(&RegistryVersionProjection {
        version_id: reg_ver,
        entry_kind: String::from("skill"),
        scope_kind: ScopeKind::Project,
        namespace: pid.to_string(),
        id: String::from("skill.rust"),
        version: 1,
        schema_version: 2,
        content_hash: sample_digest(),
        status: PublishedVersionState::Published,
        author_principal_id: String::from("pr-1"),
        discovery_receipt_id: disc_id,
        evaluation_report_id: String::from("er-1"),
        published_at_ms: 1_700_000_000_000,
        model_policy: None,
    });
    assert_roundtrip_and_reject_unknown(&RegistrySearchResponse {
        items: vec![RegistrySearchItem {
            id: String::from("skill.rust"),
            draft_id: None,
            version_id: Some(reg_ver.to_string()),
            version: 1,
            namespace: String::from("project"),
            status: String::from("published"),
            revision: 1,
        }],
        next_cursor: None,
    });

    // 19..24 Eval, Diff, Usages, Exports
    assert_roundtrip_and_reject_unknown(&RequestSkillEvaluationPayload {
        draft_id: Some(String::from("sd-1")),
        registry_version_id: None,
        content_digest: sample_digest(),
        corpus_ref: String::from("corpus:v1"),
        seed: Some(7),
        mode: String::from("deterministic"),
        budget_micros: Some(0),
    });
    assert_roundtrip_and_reject_unknown(&GetEvaluationReportQuery {
        evaluation_report_id: String::from("er-1"),
    });
    assert_roundtrip_and_reject_unknown(&EvaluationReportProjection {
        evaluation_report_id: String::from("er-1"),
        subject_kind: String::from("skill"),
        subject_id: String::from("skill.rust"),
        required_checks: String::from("schema,contract"),
        judge_policy: String::from("deterministic_only"),
        result: String::from("passed"),
        content_hash: sample_digest(),
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&GetVersionDiffQuery {
        kind: VersionArtifactKind::Skill,
        left_ref: String::from("skill.rust@1"),
        right_ref: String::from("skill.rust@2"),
        page_size: Some(50),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&VersionDiffResponse {
        kind: VersionArtifactKind::Skill,
        left_ref: String::from("skill.rust@1"),
        right_ref: String::from("skill.rust@2"),
        entries: vec![VersionDiffEntry {
            path: String::from("$.instructions"),
            change_kind: String::from("modified"),
            before: Some(String::from("old")),
            after: Some(String::from("new")),
        }],
        lines: vec![String::from("-old"), String::from("+new")],
        missing_sections: Vec::new(),
        truncated: false,
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListVersionUsagesQuery {
        kind: VersionArtifactKind::Role,
        version_id: reg_ver.to_string(),
        page_size: Some(25),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ListVersionUsagesResponse {
        items: vec![VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: run_id.to_string(),
            consumer_state: String::from("running"),
            project_id: Some(pid),
        }],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&ExportBundlePayload {
        target_ref: TypedRef {
            kind: String::from("skill_version"),
            id: reg_ver.to_string(),
            version: Some(String::from("1")),
            digest: Some(sample_digest()),
        },
        format: ReportFormat::Json,
        scope_kind: Some(ScopeKind::Project),
        include_dependencies: true,
    });
    assert_roundtrip_and_reject_unknown(&ExportReportPayload {
        report_id: Some(String::from("rep-1")),
        format: Some(ReportFormat::Markdown),
        include_evidence_refs: true,
    });

    // 25..27 Worker Evidence Channel (RecordClaim, RecordObservation, RecordJudgment)
    let subj = ClaimSubjectRef {
        subject_id: String::from("candidate-7"),
        subject_revision: 7,
        scope_id: String::from("scope-accounts"),
        scope_revision: 3,
        snapshot_ref: ClaimSnapshotRef {
            kind: ClaimSnapshotKind::SourceSnapshot,
            id: String::from("snapshot-candidate-7"),
            sha256: "1".repeat(64),
        },
    };
    let exp_ref = ExactExpectationRef {
        id: String::from("workspace-tests"),
        version: 1,
        sha256: String::from("71488d164fd911e6ffb9f65f7542827eb26286f62fa5f2dedd8fa2f971c0fe77"),
    };
    assert_roundtrip_and_reject_unknown(&ClaimProposition::Observable(
        ObservableClaimProposition::ProcessExitCode {
            expectation_ref: exp_ref.clone(),
            execution_binding_id: String::from("binding-7"),
            asserted_value: 0,
        },
    ));
    assert_roundtrip_and_reject_unknown(&ClaimProposition::Observable(
        ObservableClaimProposition::TestExpectationSatisfied {
            expectation_ref: exp_ref.clone(),
            execution_binding_id: String::from("binding-7"),
            asserted_value: true,
        },
    ));
    assert_roundtrip_and_reject_unknown(&ClaimProposition::Qualitative);

    assert_roundtrip_and_reject_unknown(&RecordClaimPayload {
        schema_version: String::from("unleash.contract-claim.v1"),
        subject: subj.clone(),
        statement: String::from("Le processus s'est terminé avec le code 0"),
        proposition: ClaimProposition::Observable(ObservableClaimProposition::ProcessExitCode {
            expectation_ref: exp_ref.clone(),
            execution_binding_id: String::from("binding-7"),
            asserted_value: 0,
        }),
        observation_ids: vec![ev_id.to_string()],
        run_id: Some(run_id),
        action_id: Some(act_id),
    });
    assert_roundtrip_and_reject_unknown(&RecordClaimPayload {
        schema_version: String::from("unleash.contract-claim.v1"),
        subject: subj.clone(),
        statement: String::from("La validation demandée a terminé avec succès sur le candidat 7."),
        proposition: ClaimProposition::Observable(
            ObservableClaimProposition::TestExpectationSatisfied {
                expectation_ref: exp_ref,
                execution_binding_id: String::from("binding-7"),
                asserted_value: true,
            },
        ),
        observation_ids: vec![String::from("test-observation-51")],
        run_id: Some(run_id),
        action_id: None,
    });
    let qual_claim = RecordClaimPayload {
        schema_version: String::from("unleash.contract-claim.v1"),
        subject: subj.clone(),
        statement: String::from("Observation qualitative"),
        proposition: ClaimProposition::Qualitative,
        observation_ids: Vec::new(),
        run_id: Some(run_id),
        action_id: None,
    };
    let qual_json = serde_json::to_string(&qual_claim).expect("sérialisation claim qualitatif");
    assert!(
        qual_json.contains("\"observation_ids\":[]"),
        "observation_ids doit toujours être sérialisé (clé required contract-claim.schema.json)"
    );
    assert_roundtrip_and_reject_unknown(&qual_claim);
    assert_roundtrip_and_reject_unknown(&RecordObservationPayload {
        adapter_id: String::from("harness.process_runner"),
        adapter_provenance: String::from("verified:process-host:v2"),
        action_id: Some(act_id),
        run_id: Some(run_id),
        snapshot_ref: Some(String::from("snap-1")),
        schema_version: 1,
        content_hash: sample_digest(),
        observed_at_ms: 1_700_000_000_000,
        summary: String::from("exit_code=0"),
        payload: None,
    });
    assert_roundtrip_and_reject_unknown(&RecordJudgmentPayload {
        contract_ref: TypedRef {
            kind: String::from("contract"),
            id: String::from("contract.tests"),
            version: Some(String::from("1")),
            digest: Some(sample_digest()),
        },
        subject: subj,
        verdict: JudgmentVerdict::Satisfied,
        observation_ids: vec![ev_id],
        claim_ids: Vec::new(),
        reason: String::from("Toutes les observations requises sont présentes"),
        authority_ref: String::from("harness:contract-engine"),
        run_id: Some(run_id),
        action_id: Some(act_id),
    });

    // 28..36 Discovery, Dependencies, Index, Snapshots, Workspaces, Knowledge
    assert_roundtrip_and_reject_unknown(&AttachDiscoveryReceiptPayload {
        discovery_receipt_id: disc_id,
        use_kind: DiscoveryUseKind::CreationObservation,
        predecessor_use_id: None,
        action_id: Some(act_id),
        target_kind: String::from("skill"),
        target_id: String::from("skill.rust"),
        target_version: Some(String::from("1")),
        target_digest: Some(sample_digest()),
        before_cursor: None,
        after_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&RequestDependencyPayload {
        producer_mission_id: m1,
        consumer_mission_id: m2,
        expected_resource_ref: String::from("artifact:schema-v33"),
        condition: None,
        reason: Some(String::from("Ordre d'intégration")),
    });
    assert_roundtrip_and_reject_unknown(&GetDependencyQuery {
        dependency_id: String::from("dep-1"),
    });
    let dep = DependencyProjection {
        dependency_id: String::from("dep-1"),
        project_id: pid,
        producer_mission_id: m1,
        consumer_mission_id: m2,
        expected_resource_ref: String::from("artifact:schema-v33"),
        condition: json!({}),
        state: DependencyState::Pending,
        satisfied_evidence_id: None,
        revision: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&dep);
    assert_roundtrip_and_reject_unknown(&ListDependenciesQuery::default());
    assert_roundtrip_and_reject_unknown(&ListDependenciesResponse {
        items: vec![dep],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&RebuildIndexPayload {
        scope: Some(String::from("all")),
        snapshot_id: None,
        analyzer_profile: None,
        reason: Some(String::from("Reconstruction manuelle")),
    });
    assert_roundtrip_and_reject_unknown(&GetSnapshotQuery {
        snapshot_id: String::from("snap-1"),
    });
    assert_roundtrip_and_reject_unknown(&SourceSnapshotProjection {
        snapshot_id: String::from("snap-1"),
        project_id: pid,
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: String::from("refs/heads/dev"),
        content_digest: sample_digest(),
        generation: 1,
        consistency: SnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: Some(sample_digest()),
        policy_revision: 1,
        revision: 1,
        observed_at_ms: 1_700_000_000_000,
        retained_until_ms: None,
        state: String::from("live"),
    });
    assert_roundtrip_and_reject_unknown(&GetWorkspaceQuery {
        workspace_id: String::from("ws-1"),
    });
    let ws = WorkspaceProjection {
        workspace_id: String::from("ws-1"),
        project_id: pid,
        kind: WorkspaceKind::GitWorktree,
        worktree_id: Some(String::from("wt-1")),
        repo_id: Some(String::from("repo-main")),
        root_path: String::from("/workspace/wt-1"),
        active_snapshot_id: Some(String::from("snap-1")),
        status: WorkspaceState::Active,
        revision: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&ws);
    assert_roundtrip_and_reject_unknown(&ListWorkspacesQuery::default());
    assert_roundtrip_and_reject_unknown(&ListWorkspacesResponse {
        items: vec![ws],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchKnowledgeQuery {
        query: Some(String::from("authorize_command")),
        kinds: Some(vec![String::from("symbol")]),
        freshness: Some(String::from("fresh")),
        page_size: Some(25),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchKnowledgeResponse {
        items: vec![KnowledgeEntryItem {
            entry_id: String::from("k-1"),
            kind: String::from("symbol"),
            title: String::from("authorize_command"),
            freshness: String::from("fresh"),
            confidence: String::from("verified"),
            provenance_ref: String::from("snap-1"),
            provenance: Some(unleash_protocol::dto::KnowledgeEntryProvenance {
                source_kind: String::from("source_snapshot"),
                source_ref: String::from("refs/heads/main"),
                digest: Some(sample_digest().as_prefixed_str()),
                observed_at_ms: Some(1_700_000_000_000),
                consistency: Some(String::from("git_tree_coherent")),
                method: Some(String::from("source_snapshot:git_snapshot")),
                access_scope: Some(format!("project:{pid}")),
            }),
        }],
        index_generation_id: Some(String::from("idx-1")),
        coverage_status: Some(String::from("complete")),
        freshness_status: Some(String::from("fresh")),
        limitations: Vec::new(),
        next_cursor: None,
    });

    // 37..43 Reports, Activity, Evidence, Events
    assert_roundtrip_and_reject_unknown(&CreateReportSnapshotPayload {
        subject: Some(ReportSubjectRef {
            kind: String::from("mission"),
            id: String::from("mission-accounts"),
        }),
        boundary: Some(String::from("current_transactional_snapshot")),
        scope: Some(String::from("project")),
        subject_kind: Some(String::from("project")),
        subject_id: Some(pid.to_string()),
        format: Some(ReportFormat::Json),
        sections: vec![String::from("summary"), String::from("evidence")],
        include_model_summary: Some(false),
        budget_micros: Some(0),
    });
    assert_roundtrip_and_reject_unknown(&GetReportSnapshotQuery {
        report_id: String::from("rep-1"),
    });
    assert_roundtrip_and_reject_unknown(&ReportSnapshotProjection {
        report_id: String::from("rep-1"),
        project_id: Some(pid),
        subject_kind: String::from("project"),
        subject_id: pid.to_string(),
        scope: String::from("project"),
        title: String::from("Rapport V1"),
        status: String::from("complete"),
        schema_version: 1,
        boundary: String::from("current_transactional_snapshot"),
        as_of_stream_id: stream_id,
        as_of_sequence: Sequence::new(10),
        access_policy_revision: 1,
        format: ReportFormat::Json,
        sections: json!([]),
        rows: vec![ReportRowProjection {
            key: String::from("row-1"),
            verdict: String::from("ObservedSuccess"),
            evidence_ref: Some(ev_id.to_string()),
        }],
        missing_sources: Vec::new(),
        content_hash: sample_digest(),
        created_by_principal_id: String::from("pr-1"),
        command_receipt_id: rid,
        revision: 1,
        created_at_ms: 1_700_000_000_000,
    });
    assert_roundtrip_and_reject_unknown(&ListReportsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListReportsResponse {
        items: vec![ReportSummaryItem {
            report_id: String::from("rep-1"),
            title: String::from("Rapport V1"),
            scope: String::from("project"),
            status: String::from("complete"),
            verdict: Some(String::from("ObservedSuccess")),
            cost_summary: Some(String::from("0.00 USD")),
            format: ReportFormat::Json,
            revision: 1,
            created_at_ms: 1_700_000_000_000,
        }],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&CompareReportsQuery {
        left_report_id: String::from("rep-1"),
        right_report_id: String::from("rep-2"),
        page_size: Some(25),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&CompareReportsResponse {
        left_report_id: String::from("rep-1"),
        right_report_id: String::from("rep-2"),
        entries: vec![ReportDiffEntry {
            key: String::from("row-1"),
            left_verdict: Some(String::from("ObservedSuccess")),
            right_verdict: Some(String::from("ObservedFailure")),
            summary: String::from("Régression détectée"),
        }],
        missing_sections: Vec::new(),
        truncated: false,
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetActivitySnapshotQuery {
        run_id: Some(run_id),
        mission_id: None,
        limit: Some(50),
    });
    assert_roundtrip_and_reject_unknown(&GetActivitySnapshotResponse {
        stream_id,
        sequence: Sequence::new(42),
        active_runs: 1,
        active_terminals: 1,
        unknown_outcome_actions: 0,
        recent_events: Vec::new(),
    });
    assert_roundtrip_and_reject_unknown(&ReadEvidenceQuery {
        evidence_id: ev_id,
        offset: Some(0),
        max_bytes: Some(4096),
    });
    assert_roundtrip_and_reject_unknown(&ReadEvidenceResponse {
        evidence_id: ev_id,
        kind: String::from("observation"),
        action_id: Some(act_id),
        run_id: Some(run_id),
        snapshot_ref: None,
        object_hash: sample_digest(),
        producer_id: String::from("harness:adapter"),
        observed_at_ms: 1_700_000_000_000,
        availability: String::from("available"),
        summary: String::from("exit_code=0"),
        media_type: String::from("application/json"),
        total_bytes: 16,
        offset: 0,
        content: Some(String::from("{\"exit_code\":0}")),
        has_more: false,
    });
    assert_roundtrip_and_reject_unknown(&SearchEventsQuery {
        event_type: Some(String::from("ProjectCreated")),
        aggregate_id: None,
        after_sequence: Some(Sequence::new(0)),
        before_sequence: None,
        query: None,
        page_size: Some(50),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchEventsResponse {
        items: Vec::new(),
        next_cursor: None,
    });
}

#[test]
fn domain_5_connectors_17_operations_roundtrip_and_v33_enums() {
    let ev_id = EvidenceId::from_u128(50);
    let rid = ReceiptId::from_u128(51);

    // 1..9 Commands (incluant alias GUI "onedrive" -> MicrosoftGraph)
    let onedrive_gui: ConnectAccountPayload = from_json_str_strict(
        r#"{"provider":"onedrive","client_profile":"ovpt_official","pkce":true}"#,
    )
    .expect("alias onedrive doit être accepté pour ConnectAccount");
    assert_eq!(onedrive_gui.provider, ConnectorProviderKind::MicrosoftGraph);

    assert_roundtrip_and_reject_unknown(&ConnectAccountPayload {
        provider: ConnectorProviderKind::GoogleDrive,
        client_profile: Some(ConnectorClientProfile::BringYourOwn),
        profile_ref: Some(String::from("byo-1")),
        requested_scopes: vec![String::from("drive.readonly")],
        secret_ref_id: Some(String::from("sref-1")),
        pkce: Some(true),
        auth_mode: Some(String::from("oauth_pkce")),
        account_id: None,
    });
    assert_roundtrip_and_reject_unknown(&CancelAccountConnectionPayload {
        connection_id: Some(String::from("conn-1")),
        reason: Some(String::from("Annulé par l'utilisateur")),
    });
    assert_roundtrip_and_reject_unknown(&DisconnectAccountPayload {
        connector_account_id: Some(String::from("acc-1")),
        revocation: Some(RevocationScope::LocalOnly),
        reason: Some(String::from("Déconnexion")),
    });
    assert_roundtrip_and_reject_unknown(&TestConnectorAccountPayload {
        connector_account_id: Some(String::from("acc-1")),
        provider: Some(ConnectorProviderKind::GoogleDrive),
        auth_mode: Some(String::from("oauth_pkce")),
        bounded_check: Some(true),
        max_items: Some(5),
    });
    assert_roundtrip_and_reject_unknown(&AssignResourcePayload {
        connector_account_id: String::from("acc-1"),
        resource_id: String::from("res-1"),
        owner_type: ConnectorOwnerType::Project,
        owner_id: String::from("proj-1"),
        access_mode: ConnectorAccessMode::ReadSnapshotPinned,
        revision_policy: RevisionPolicy::PinnedRevision,
        pinned_snapshot_id: Some(String::from("csnap-1")),
    });
    assert_roundtrip_and_reject_unknown(&AssignDocumentScopePayload {
        connector_account_id: Some(String::from("acc-1")),
        root: String::from("/Specs"),
        filters: None,
        owner_type: Some(ConnectorOwnerType::Project),
        owner_id: Some(String::from("proj-1")),
        access_mode: ConnectorAccessMode::ReadOnly,
        revision_policy: Some(RevisionPolicy::LatestAtActivation),
    });
    assert_roundtrip_and_reject_unknown(&RemoveAssignmentPayload {
        assignment_id: Some(String::from("asg-1")),
        reason: Some(String::from("Unpin")),
    });
    assert_roundtrip_and_reject_unknown(&ConfigureWatchPayload {
        connector_account_id: String::from("acc-1"),
        scope: serde_json::Map::new(),
        poll_interval_s: 300,
        state: Some(ConnectorWatchState::Active),
    });
    assert_roundtrip_and_reject_unknown(&RefreshResourcePayload {
        connector_account_id: Some(String::from("acc-1")),
        resource_id: Some(String::from("res-1")),
        mode: Some(String::from("delta_sync")),
        force_full_resync: Some(false),
    });

    // 10..17 Queries & vérifications des enums schéma v33
    let snap = ConnectorResourceSnapshotProjection {
        snapshot_id: String::from("csnap-1"),
        resource_id: String::from("res-1"),
        connector_account_id: String::from("acc-1"),
        auth_generation: 1,
        revision_ref: String::from("rev-42"),
        content_hash: sample_digest(),
        extraction_version: String::from("ext-v1"),
        capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
        byte_count: 1024,
        evidence_ref: Some(ev_id),
        observed_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&snap);
    for (raw, expected) in [
        (
            "\"immutable_version_coherent\"",
            CaptureConsistency::ImmutableVersionCoherent,
        ),
        ("\"unverified\"", CaptureConsistency::Unverified),
        ("\"inconsistent\"", CaptureConsistency::Inconsistent),
    ] {
        let parsed: CaptureConsistency = from_json_str_strict(raw).unwrap();
        assert_eq!(parsed, expected);
    }

    let res = ConnectorResourceProjection {
        resource_id: String::from("res-1"),
        connector_account_id: String::from("acc-1"),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: String::from("page"),
        provider_object_id: String::from("notion-123"),
        container_id: None,
        title: String::from("Architecture"),
        path: String::from("/Specs/Architecture"),
        mime_type: Some(String::from("text/markdown")),
        parent_refs: Vec::new(),
        display_url: None,
        revision_hint: Some(String::from("rev-42")),
        capabilities: vec![String::from("preview_markdown")],
        access_state: ResourceAccessState::Accessible,
        latest_snapshot: Some(snap),
        permissions_observed_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&BrowseResourcesQuery::default());
    assert_roundtrip_and_reject_unknown(&BrowseResourcesResponse {
        items: vec![res.clone()],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchResourcesQuery {
        connector_account_id: Some(String::from("acc-1")),
        query: Some(String::from("Architecture")),
        resource_kind: None,
        page_size: Some(20),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&SearchResourcesResponse {
        items: vec![res.clone()],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetResourceQuery {
        resource_id: String::from("res-1"),
        connector_account_id: Some(String::from("acc-1")),
    });
    assert_roundtrip_and_reject_unknown(&res);
    assert_roundtrip_and_reject_unknown(&PreviewResourceQuery {
        resource_id: String::from("res-1"),
        snapshot_id: Some(String::from("csnap-1")),
        max_bytes: Some(8192),
    });
    assert_roundtrip_and_reject_unknown(&PreviewResourceResponse {
        resource_id: String::from("res-1"),
        snapshot_id: Some(String::from("csnap-1")),
        capture_consistency: CaptureConsistency::Unverified,
        media_type: String::from("text/markdown"),
        render_capabilities: vec![String::from("markdown")],
        preview_text: Some(String::from("# Titre")),
        truncated: false,
    });

    assert_roundtrip_and_reject_unknown(&ListAssignmentsQuery::default());
    let asg = ConnectorAssignmentProjection {
        assignment_id: String::from("asg-1"),
        connector_account_id: String::from("acc-1"),
        target_kind: String::from("document_scope"),
        resource_id: None,
        root: String::from("/Specs"),
        scope_descriptor: Some(json!({"root":"/Specs"})),
        owner_type: ConnectorOwnerType::Project,
        owner_id: String::from("proj-1"),
        access_mode: ConnectorAccessMode::ReadOnly,
        revision_policy: RevisionPolicy::LatestAtActivation,
        pinned_snapshot_id: None,
        state: String::from("active"),
        revision: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&ListAssignmentsResponse {
        items: vec![asg],
        next_cursor: None,
    });

    let acc = ConnectorAccountProjection {
        account_id: String::from("acc-1"),
        provider: ConnectorProviderKind::GoogleDrive,
        client_profile: ConnectorClientProfile::OvptOfficial,
        profile_ref: None,
        principal_issuer: String::from("https://accounts.google.com"),
        principal_subject_type: String::from("user"),
        principal_subject_id: String::from("sub-123"),
        tenant_or_workspace_id: None,
        binding_digest: sample_digest().as_prefixed_str(),
        auth_generation: 1,
        secret_ref_id: Some(String::from("sref-1")),
        consented_scopes: vec![String::from("drive.readonly")],
        scope: String::from("read_only"),
        status: ConnectorAccountState::Active,
        revision: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    assert_roundtrip_and_reject_unknown(&ListConnectorAccountsQuery::default());
    assert_roundtrip_and_reject_unknown(&ListConnectorAccountsResponse {
        items: vec![acc.clone()],
        next_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetConnectorAccountQuery {
        connector_account_id: String::from("acc-1"),
    });
    assert_roundtrip_and_reject_unknown(&acc);

    // Vérifie les 6 états normatifs de connector_account_connections
    assert_roundtrip_and_reject_unknown(&GetAccountConnectionQuery {
        connection_id: String::from("conn-1"),
    });
    for (raw, expected) in [
        ("\"pending\"", AccountConnectionState::Pending),
        (
            "\"user_action_required\"",
            AccountConnectionState::UserActionRequired,
        ),
        ("\"connected\"", AccountConnectionState::Connected),
        ("\"cancelled\"", AccountConnectionState::Cancelled),
        ("\"expired\"", AccountConnectionState::Expired),
        ("\"failed\"", AccountConnectionState::Failed),
    ] {
        let state: AccountConnectionState = from_json_str_strict(raw).unwrap();
        assert_eq!(state, expected);
        assert_roundtrip_and_reject_unknown(&AccountConnectionProjection {
            connection_id: String::from("conn-1"),
            connector_account_id: None,
            provider_kind: ConnectorProviderKind::GoogleDrive,
            client_profile: ConnectorClientProfile::OvptOfficial,
            profile_ref: None,
            requested_scopes: vec![String::from("drive.readonly")],
            state,
            consent_url: Some(String::from("https://accounts.google.com/o/oauth2/v2/auth")),
            remediation: None,
            failure_reason_code: None,
            command_receipt_id: Some(rid),
            expires_at_ms: 1_700_000_600_000,
            created_by_actor: String::from("uid:501"),
            revision: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        });
    }

    // Rejet strict d'un champ secret/PKCE non autorisé dans AccountConnectionProjection
    assert!(
        from_json_str_strict::<ConnectAccountPayload>(
            r#"{"provider":"google_drive","refresh_token":"SECRET_VALUE"}"#
        )
        .is_err()
    );
}

#[test]
fn domain_6_security_recovery_13_operations_roundtrip_and_zero_raw_secrets() {
    let act_id = ActionId::from_u128(60);
    let ev_id = EvidenceId::from_u128(61);
    let inv_id = InvocationId::from_u128(62);
    let man_id = ManifestId::from_u128(63);
    let bkp_id = BackupId::from_u128(64);

    // 1..3 Secrets (zéro secret brut)
    assert_roundtrip_and_reject_unknown(&BeginSecretImportPayload {
        namespace: String::from("provider"),
        purpose: String::from("api_key"),
        secret_kind: Some(String::from("api_key")),
        target_kind: String::from("native_os_prompt"),
        target_id: Some(String::from("prof-1")),
        scope_kind: Some(ScopeKind::User),
        scope_id: Some(String::from("default")),
        client_kind: Some(SecretImportClientKind::GuiNative),
    });
    assert!(
        from_json_str_strict::<BeginSecretImportPayload>(
            r#"{"namespace":"provider","purpose":"api_key","target_kind":"native_os_prompt","secret_value":"sk-live-leak"}"#
        )
        .is_err(),
        "BeginSecretImportPayload doit rejeter tout champ de secret brut"
    );

    let set_ref = SetSecretReferencePayload {
        secret_ref_id: Some(String::from("sref-1")),
        opaque_secret_ref: SecretRef::new("keychain:unleash:opaque-id-001").unwrap(),
        target_kind: String::from("provider_profile"),
        target_id: String::from("prof-1"),
        scope_kind: Some(ScopeKind::User),
        scope_id: Some(String::from("default")),
        reason: Some(String::from("Liaison profil")),
    };
    let debug_str = format!("{set_ref:?}");
    assert!(
        !debug_str.contains("opaque-id-001"),
        "Debug sur SetSecretReferencePayload ne doit jamais révéler le contenu de SecretRef"
    );
    assert_roundtrip_and_reject_unknown(&set_ref);

    assert_roundtrip_and_reject_unknown(&RevokeSecretReferencePayload {
        secret_ref_id: Some(String::from("sref-1")),
        revocation: Some(RevocationScope::LocalOnly),
        reason: Some(String::from("Rotation")),
    });

    // 4..7 Approvals & Subjects
    assert_roundtrip_and_reject_unknown(&ResolveActionApprovalPayload {
        action_id: act_id,
        approval_scope: String::from("git.push:refs/heads/main"),
        payload_digest: sample_digest(),
        decision: ApprovalDecision::Approve,
        reason: String::from("Approuvé par l'opérateur humain"),
    });
    assert_roundtrip_and_reject_unknown(&SuspendSubjectPayload {
        subject_kind: Some(String::from("agent")),
        subject_id: Some(String::from("ag-1")),
        scope_kind: Some(ScopeKind::Global),
        scope_id: Some(String::from("global")),
        reason: String::from("Suspension préventive"),
        propagate_to_guard: Some(true),
    });
    assert_roundtrip_and_reject_unknown(&ResumeSubjectPayload {
        subject_kind: Some(String::from("agent")),
        subject_id: Some(String::from("ag-1")),
        scope_kind: Some(ScopeKind::Global),
        scope_id: Some(String::from("global")),
        reason: String::from("Incident clos"),
        propagate_to_guard: Some(true),
    });
    assert_roundtrip_and_reject_unknown(&RevokeSubjectPayload {
        subject_kind: Some(String::from("agent")),
        subject_id: Some(String::from("ag-1")),
        scope_kind: Some(ScopeKind::Global),
        scope_id: Some(String::from("global")),
        reason: String::from("Révocation définitive"),
        propagate_to_guard: Some(true),
    });

    // 8..12 Reconciliation, Recovery & Backup
    assert_roundtrip_and_reject_unknown(&ReconcileActionPayload {
        action_id: act_id,
        outcome: Some(ReconcileActionOutcome::ConfirmedFailureNoEffect),
        observation_evidence_id: Some(ev_id),
        evidence_ref: Some(ev_id.to_string()),
        reason: String::from("Observation confirmant l'absence d'effet"),
    });
    assert_roundtrip_and_reject_unknown(&ResolveActionOutcomePayload {
        action_id: act_id,
        disposition: String::from("acknowledge_unknown"),
        evidence_ref: Some(ev_id.to_string()),
        evidence_ids: vec![ev_id],
        reason: String::from("Décision humaine documentée sans faux succès"),
    });
    assert_roundtrip_and_reject_unknown(&ResumeRecoveredInvocationPayload {
        invocation_id: inv_id,
        neutralization_evidence_id: Some(ev_id),
        context_manifest_id: Some(man_id),
        budget_verified: Some(true),
        reason: String::from("Ancien exécuteur neutralisé"),
    });
    assert_roundtrip_and_reject_unknown(&ValidateBackupPayload {
        backup_id: Some(bkp_id),
        manifest_path: Some(String::from("/backups/b1/manifest.json")),
        expected_manifest_digest: Some(sample_digest()),
    });
    assert_roundtrip_and_reject_unknown(&RestoreBackupPayload {
        backup_id: Some(bkp_id),
        manifest_path: Some(String::from("/backups/b1/manifest.json")),
        expected_manifest_digest: Some(sample_digest()),
        confirm_exclusive_recovery: true,
        reason: Some(String::from("Restauration après corruption")),
    });

    // 13. GetSecretReferenceStatus
    assert_roundtrip_and_reject_unknown(&GetSecretReferenceStatusQuery {
        secret_ref_id: Some(String::from("sref-1")),
        namespace: Some(String::from("provider")),
        target_kind: None,
        target_id: None,
        scope_kind: Some(ScopeKind::User),
        scope_id: Some(String::from("default")),
        page_size: Some(25),
        opaque_cursor: None,
    });
    assert_roundtrip_and_reject_unknown(&GetSecretReferenceStatusResponse {
        items: vec![SecretReferenceStatusProjection {
            secret_ref_id: String::from("sref-1"),
            namespace: String::from("provider"),
            purpose: String::from("api_key"),
            secret_kind: String::from("api_key"),
            target_kind: String::from("provider_profile"),
            target_id: String::from("prof-1"),
            scope_kind: ScopeKind::User,
            scope_id: String::from("default"),
            backend_kind: String::from("os_keychain"),
            status: SecretReferenceState::Active,
            local_revoked_at_ms: None,
            remote_revocation_state: RemoteRevocationState::Unsupported,
            revision: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        }],
        next_cursor: None,
    });
}

#[test]
fn normative_dossier_examples_and_gui_tui_payloads_deserialize_strictly() {
    // E1 — Exemple normatif verbatim F016/interfaces.md:11-37 (RecordClaim)
    let f016_claim_json = r#"{
        "schema_version": "unleash.contract-claim.v1",
        "subject": {
            "subject_id": "candidate-7",
            "subject_revision": 7,
            "scope_id": "scope-accounts",
            "scope_revision": 3,
            "snapshot_ref": {
                "kind": "source_snapshot",
                "id": "snapshot-candidate-7",
                "sha256": "1111111111111111111111111111111111111111111111111111111111111111"
            }
        },
        "statement": "La validation demandée a terminé avec succès sur le candidat 7.",
        "proposition": {
            "kind": "observable",
            "predicate_ref": {
                "id": "test.expectation_satisfied",
                "version": 1
            },
            "expectation_ref": {
                "id": "workspace-tests",
                "version": 1,
                "sha256": "71488d164fd911e6ffb9f65f7542827eb26286f62fa5f2dedd8fa2f971c0fe77"
            },
            "execution_binding_id": "binding-7",
            "asserted_value": true
        },
        "observation_ids": ["test-observation-51"]
    }"#;
    let claim: RecordClaimPayload =
        from_json_str_strict(f016_claim_json).expect("exemple normatif F016 RecordClaim");
    assert_eq!(claim.subject.subject_id, "candidate-7");
    assert_eq!(claim.subject.subject_revision, 7);
    assert_eq!(
        claim.subject.snapshot_ref.kind,
        ClaimSnapshotKind::SourceSnapshot
    );
    assert_eq!(
        claim.proposition,
        ClaimProposition::Observable(ObservableClaimProposition::TestExpectationSatisfied {
            expectation_ref: ExactExpectationRef {
                id: String::from("workspace-tests"),
                version: 1,
                sha256: String::from(
                    "71488d164fd911e6ffb9f65f7542827eb26286f62fa5f2dedd8fa2f971c0fe77"
                ),
            },
            execution_binding_id: String::from("binding-7"),
            asserted_value: true,
        })
    );
    assert_eq!(claim.observation_ids, vec!["test-observation-51"]);
    assert_roundtrip_and_reject_unknown(&claim);

    // E1 négatifs : mauvais type de valeur pour un prédicat fermé, prédicat inconnu,
    // ou omission de la clé obligatoire `observation_ids`.
    let wrong_value_for_exit_code = r#"{
        "kind": "observable",
        "predicate_ref": { "id": "process.exit_code", "version": 1 },
        "expectation_ref": {
            "id": "exp-1",
            "version": 1,
            "sha256": "71488d164fd911e6ffb9f65f7542827eb26286f62fa5f2dedd8fa2f971c0fe77"
        },
        "execution_binding_id": "binding-1",
        "asserted_value": true
    }"#;
    assert!(
        from_json_str_strict::<ClaimProposition>(wrong_value_for_exit_code).is_err(),
        "process.exit_code v1 doit refuser un booléen"
    );

    let wrong_value_for_test_sat = r#"{
        "kind": "observable",
        "predicate_ref": { "id": "test.expectation_satisfied", "version": 1 },
        "expectation_ref": {
            "id": "exp-1",
            "version": 1,
            "sha256": "71488d164fd911e6ffb9f65f7542827eb26286f62fa5f2dedd8fa2f971c0fe77"
        },
        "execution_binding_id": "binding-1",
        "asserted_value": 0
    }"#;
    assert!(
        from_json_str_strict::<ClaimProposition>(wrong_value_for_test_sat).is_err(),
        "test.expectation_satisfied v1 doit refuser un entier"
    );

    let unknown_predicate = r#"{
        "kind": "observable",
        "predicate_ref": { "id": "custom.invented_predicate", "version": 1 },
        "expectation_ref": {
            "id": "exp-1",
            "version": 1,
            "sha256": "71488d164fd911e6ffb9f65f7542827eb26286f62fa5f2dedd8fa2f971c0fe77"
        },
        "execution_binding_id": "binding-1",
        "asserted_value": true
    }"#;
    assert!(
        from_json_str_strict::<ClaimProposition>(unknown_predicate).is_err(),
        "tout prédicat hors liste fermée V1 doit être rejeté"
    );

    let missing_obs_ids = r#"{
        "schema_version": "unleash.contract-claim.v1",
        "subject": {
            "subject_id": "candidate-7",
            "subject_revision": 7,
            "scope_id": "scope-accounts",
            "scope_revision": 3,
            "snapshot_ref": {
                "kind": "git_tree",
                "id": "tree-7",
                "sha256": "1111111111111111111111111111111111111111111111111111111111111111"
            }
        },
        "statement": "qualitatif",
        "proposition": { "kind": "qualitative" }
    }"#;
    assert!(
        from_json_str_strict::<RecordClaimPayload>(missing_obs_ids).is_err(),
        "observation_ids est requis par contract-claim.schema.json"
    );

    // E2 — F004/interfaces.md:74 + GUI MissionsSpace.tsx + TUI conversations.rs
    let gui_mission_decision: RecordMissionDecisionPayload = from_json_str_strict(
        r#"{
            "subject_id": "mission-accounts",
            "criteria_revision": 2,
            "owner_ref": "uid:501",
            "owner_epoch": 1,
            "verdict": "accept",
            "evidence_bundle_id": null,
            "reviewed_revision": 2,
            "reason": "Validation explicite GUI",
            "confirmed_explicitly": true
        }"#,
    )
    .expect("payload GUI RecordMissionDecision");
    assert_eq!(
        gui_mission_decision.subject_id.as_deref(),
        Some("mission-accounts")
    );
    assert_eq!(gui_mission_decision.confirmed_explicitly, Some(true));

    let tui_mission_decision: RecordMissionDecisionPayload =
        from_json_str_strict(r#"{"decision_id":"dec-9","verdict":"accept"}"#)
            .expect("payload TUI RecordMissionDecision");
    assert_eq!(tui_mission_decision.decision_id.as_deref(), Some("dec-9"));
    assert_eq!(tui_mission_decision.verdict, "accept");

    let tui_goal_decision: RecordGoalDecisionPayload =
        from_json_str_strict(r#"{"decision_id":"dec-10","verdict":"reject"}"#)
            .expect("payload TUI RecordGoalDecision");
    assert_eq!(tui_goal_decision.decision_id.as_deref(), Some("dec-10"));

    // E3 — F019/interfaces.md & ipc-and-apis.md:15 (ClientUpload, ResourceRef, parent_data_revision_ref)
    let digest_str = sample_digest().as_prefixed_str();
    let import_upload_json = format!(
        r#"{{
            "source": {{"kind": "client_upload", "byte_length": 2048, "sha256": "{digest_str}"}},
            "parent_data_revision_ref": "dr-parent-1",
            "correction_provenance_ref": "correction-receipt-7"
        }}"#
    );
    let import_upload: ImportAutomationDataPayload =
        from_json_str_strict(&import_upload_json).expect("ImportAutomationData client_upload");
    assert_eq!(
        import_upload.parent_data_revision_ref.as_deref(),
        Some("dr-parent-1")
    );
    assert_eq!(
        import_upload.correction_provenance_ref.as_deref(),
        Some("correction-receipt-7")
    );

    let import_res_ref: ImportAutomationDataPayload = from_json_str_strict(
        r#"{
            "source": {
                "kind": "resource_ref",
                "resource_ref": "connector:gdrive:res-9",
                "snapshot_id": "csnap-9"
            }
        }"#,
    )
    .expect("ImportAutomationData resource_ref");
    assert!(matches!(
        import_res_ref.source,
        AutomationDataSource::ResourceRef { .. }
    ));

    // E4–E8 — Exemples canoniques F007, F010, F016 et payloads exacts TUI
    let f007_bind_role: BindRolePayload = from_json_str_strict(
        r#"{
            "run_id": "run-feature-12",
            "slot_id": "implementation",
            "role_ref": {
                "id": "role.repository.developer",
                "version": 3,
                "scope": {
                    "kind": "repository",
                    "owner_id": "repo-ovpt-fixture"
                }
            },
            "discovery_receipt_id": "discovery-roles-12",
            "justification": "Version adaptée au format de sortie requis par la mission",
            "evidence_bundle_id": "evidence-role-fit-12"
        }"#,
    )
    .expect("exemple normatif F007 BindRole");
    assert_eq!(f007_bind_role.slot_id, "implementation");
    assert_eq!(f007_bind_role.role_ref.as_ref().map(|r| r.version), Some(3));

    let f010_publish: PublishIntegrationPayload = from_json_str_strict(
        r#"{
            "candidate_id": "candidate-7",
            "expected_candidate_revision": 4,
            "target_ref": "refs/heads/integration",
            "lease_id": "lease-target-9",
            "lease_epoch": 12,
            "scope_id": "scope-integration-1"
        }"#,
    )
    .expect("exemple normatif F010 PublishIntegration");
    assert_eq!(f010_publish.candidate_revision, Some(4));
    assert_eq!(f010_publish.lease_id.as_deref(), Some("lease-target-9"));

    let f016_report: CreateReportSnapshotPayload = from_json_str_strict(
        r#"{
            "subject": {
                "kind": "mission",
                "id": "mission-accounts"
            },
            "boundary": "current_transactional_snapshot",
            "sections": ["outcome", "deliverables", "evidence", "discovery", "uncertainties"],
            "include_model_summary": false,
            "format": "json"
        }"#,
    )
    .expect("exemple normatif F016 CreateReportSnapshot");
    assert_eq!(
        f016_report.boundary.as_deref(),
        Some("current_transactional_snapshot")
    );
    assert_eq!(f016_report.include_model_summary, Some(false));

    // Payloads TUI exacts (settings.rs, automations.rs, reports.rs, agents.rs, workspaces.rs, terminals.rs)
    let tui_connect: ConnectAccountPayload = from_json_str_strict(
        r#"{"account_id":"acc-1","provider":"google_drive","auth_mode":"oauth_pkce"}"#,
    )
    .expect("payload TUI ConnectAccount");
    assert_eq!(tui_connect.auth_mode.as_deref(), Some("oauth_pkce"));

    let tui_test_conn: TestConnectorAccountPayload = from_json_str_strict(
        r#"{"account_id":"acc-1","provider":"google_drive","auth_mode":"oauth_pkce"}"#,
    )
    .expect("payload TUI TestConnectorAccount");
    assert_eq!(
        tui_test_conn.provider,
        Some(ConnectorProviderKind::GoogleDrive)
    );

    let tui_eval_auto: EvaluateAutomationDraftPayload = from_json_str_strict(
        r#"{"template_id":"tpl-1","target":"fixture","model_policy":"forbidden","dry_run":true}"#,
    )
    .expect("payload TUI EvaluateAutomationDraft");
    assert_eq!(tui_eval_auto.template_id.as_deref(), Some("tpl-1"));
    assert_eq!(tui_eval_auto.model_policy, Some(ModelPolicy::Forbidden));

    let tui_accept_step: AcceptStepPayload = from_json_str_strict(r#"{"reason":"Validation TUI"}"#)
        .expect("payload TUI AcceptStep avec nom canonique reason");
    assert_eq!(tui_accept_step.reason.as_deref(), Some("Validation TUI"));
    assert!(
        from_json_str_strict::<AcceptStepPayload>(r#"{"step_reason":"Validation TUI"}"#).is_err(),
        "l'ancien alias silencieux step_reason doit être rejeté en v2"
    );

    let tui_repair: RepairAutomationPayload =
        from_json_str_strict(r#"{"source_report_id":"rep-42"}"#)
            .expect("payload TUI RepairAutomation avec nom canonique source_report_id");
    assert_eq!(tui_repair.source_report_id.as_deref(), Some("rep-42"));
    assert!(
        from_json_str_strict::<RepairAutomationPayload>(r#"{"report_id":"rep-42"}"#).is_err(),
        "l'ancien alias silencieux report_id doit être rejeté sur RepairAutomation en v2"
    );
    assert!(
        from_json_str_strict::<ImportAutomationDataPayload>(
            r#"{"source":{"kind":"project_file","path":"a.csv"},"parent_data_revision_id":"dr-0"}"#
        )
        .is_err(),
        "l'ancien alias silencieux parent_data_revision_id doit être rejeté en v2"
    );

    let ag_id = AgentId::from_u128(99);
    let tui_interrupt: RequestInterruptionPayload =
        from_json_str_strict(&format!(r#"{{"agent_id":"{ag_id}"}}"#))
            .expect("payload TUI RequestInterruption");
    assert_eq!(tui_interrupt.agent_id, Some(ag_id));

    let tui_reassign: RequestAgentReassignmentPayload =
        from_json_str_strict(&format!(r#"{{"agent_id":"{ag_id}"}}"#))
            .expect("payload TUI RequestAgentReassignment");
    assert_eq!(tui_reassign.agent_id, Some(ag_id));

    let tui_retire: RetireWorktreePayload =
        from_json_str_strict(r#"{"worktree_id":"wt-9","path":"/workspace/wt-9"}"#)
            .expect("payload TUI RetireWorktree");
    assert_eq!(tui_retire.path.as_deref(), Some("/workspace/wt-9"));

    let tui_diff: GetWorkspaceDiffQuery =
        from_json_str_strict(r#"{"repo_id":"repo-main"}"#).expect("payload TUI GetWorkspaceDiff");
    assert_eq!(tui_diff.repo_id.as_deref(), Some("repo-main"));

    let act_id = ActionId::from_u128(101);
    let tui_reconcile: ReconcileActionPayload = from_json_str_strict(&format!(
        r#"{{
            "action_id": "{act_id}",
            "outcome": "observation_unavailable",
            "reason": "Réconciliation explicite demandée via TUI"
        }}"#
    ))
    .expect("payload TUI ReconcileAction observation_unavailable");
    assert_eq!(
        tui_reconcile.outcome,
        Some(ReconcileActionOutcome::ObservationUnavailable)
    );

    // 11. CreateRunSource::AutomationVersion (AUTO-01)
    let auto_run = CreateRunPayload {
        mission_id: MissionId::from_u128(102),
        source: CreateRunSource::AutomationVersion {
            id: String::from("av-demo-1"),
            version: 1,
            digest: sample_digest(),
            automation_mode: AutomationMode::Replay,
            data_revision_ref: String::from("dr-demo-1"),
        },
        purpose: CreateRunPurpose::Operational,
        predecessor_run_id: None,
        selection_reason: String::from("Déclenchement replay mécanique"),
        scope_ref: sample_digest(),
        inputs: None,
    };
    assert_roundtrip_and_reject_unknown(&auto_run);
}
