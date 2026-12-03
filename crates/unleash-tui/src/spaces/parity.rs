// SPDX-License-Identifier: Apache-2.0
//! Registre déclaratif et compilé des dix espaces TUI, des 58 groupes `PAR-*`
//! et du mapping vers les 204 opérations `IPC` (`op_*`) du catalogue (`REQ-CLI-001`).
//!
//! Toute la table est embarquée à la compilation : le produit ne lit jamais `.claude/`
//! à l'exécution (`INV-*`).

use std::collections::BTreeSet;

use unleash_protocol::{OperationKind, OperationName};

use crate::state::{PaletteCommand, Space};

/// Descripteur déclaratif d'un des dix espaces normatifs de la TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceDescriptor {
    /// Variante canonique de l'espace dans [`Space`].
    pub space: Space,
    /// Identifiant canonique de l'espace (`overview`, `workspaces`, etc.).
    pub id: &'static str,
    /// Libellé principal affiché dans les onglets.
    pub title: &'static str,
    /// Domaine fonctionnel principal porté par cet espace.
    pub domain_focus: &'static str,
    /// Raccourci clavier direct (`1`..`9`, `0`).
    pub shortcut: &'static str,
}

/// Table ordonnée des dix espaces TUI (`1..9, 0`).
pub const TUI_SPACES: [SpaceDescriptor; 10] = [
    SpaceDescriptor {
        space: Space::Overview,
        id: "overview",
        title: "Overview",
        domain_focus: "Overview & Onboarding Q-20",
        shortcut: "1",
    },
    SpaceDescriptor {
        space: Space::Workspaces,
        id: "workspaces",
        title: "Workspaces",
        domain_focus: "Workspaces, Worktrees & Diffs",
        shortcut: "2",
    },
    SpaceDescriptor {
        space: Space::Agents,
        id: "agents",
        title: "Agents",
        domain_focus: "Agents, Sessions & Invocations",
        shortcut: "3",
    },
    SpaceDescriptor {
        space: Space::Conversations,
        id: "conversations",
        title: "Conversations",
        domain_focus: "Missions, Conversations & Décisions",
        shortcut: "4",
    },
    SpaceDescriptor {
        space: Space::Workflows,
        id: "workflows",
        title: "Workflows",
        domain_focus: "Workflows & Automations Q-20",
        shortcut: "5",
    },
    SpaceDescriptor {
        space: Space::Skills,
        id: "skills",
        title: "Skills Studio",
        domain_focus: "Studio Skills, Rôles & Contrats",
        shortcut: "6",
    },
    SpaceDescriptor {
        space: Space::Knowledge,
        id: "knowledge",
        title: "Knowledge",
        domain_focus: "Knowledge, Index & Sources",
        shortcut: "7",
    },
    SpaceDescriptor {
        space: Space::Activity,
        id: "activity",
        title: "Activity",
        domain_focus: "Terminals, PTY & Réconciliation",
        shortcut: "8",
    },
    SpaceDescriptor {
        space: Space::Reports,
        id: "reports",
        title: "Reports",
        domain_focus: "Reports, Preuves & Réparations",
        shortcut: "9",
    },
    SpaceDescriptor {
        space: Space::Settings,
        id: "settings",
        title: "Settings",
        domain_focus: "Settings, Connectors, AI-Guard & Secrets",
        shortcut: "0",
    },
];

/// Opération rattachée à un groupe de parité et son identifiant `IPC` (`op_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParityOperation {
    /// Variante canonique du protocole.
    pub operation: OperationName,
    /// Nom de commande `IPC` normalisé (`op_<snake_case>`).
    pub ipc_name: &'static str,
    /// Nature de l'opération (`command`, `query`, `stream`).
    pub kind: OperationKind,
}

/// Groupe normatif `PAR-*` raccordé à son espace TUI, sa palette et ses opérations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParityGroup {
    /// Identifiant `PAR-*` (ex. `PAR-OVERVIEW-01`).
    pub id: &'static str,
    /// Espace TUI propriétaire.
    pub space: Space,
    /// Volet fonctionnel associé.
    pub domain: &'static str,
    /// Raccourci indicatif affiché dans la palette.
    pub shortcut: &'static str,
    /// Entrée lisible dans la palette de commandes.
    pub palette_label: &'static str,
    /// Opération principale exécutée lors de la sélection.
    pub primary_operation: OperationName,
    /// Opérations exhaustives couvertes par ce groupe.
    pub operations: &'static [ParityOperation],
}

/// Les quatre opérations internes worker/handshake exclues des surfaces client.
pub const EXCLUDED_INTERNAL_OPERATIONS: [OperationName; 4] = [
    OperationName::Hello,
    OperationName::RecordClaim,
    OperationName::RecordJudgment,
    OperationName::RecordObservation,
];

/// Convertit une [`OperationName`] en son identifiant `IPC` `op_*` normalisé.
#[expect(
    clippy::too_many_lines,
    reason = "Table exhaustive 1-à-1 des 204 opérations du catalogue vers op_*"
)]
#[must_use]
pub const fn operation_to_ipc_name(operation: OperationName) -> &'static str {
    match operation {
        OperationName::AcceptStep => "op_accept_step",
        OperationName::AcquireTerminal => "op_acquire_terminal",
        OperationName::ApplyGuidedSetup => "op_apply_guided_setup",
        OperationName::AssignDocumentScope => "op_assign_document_scope",
        OperationName::AssignMission => "op_assign_mission",
        OperationName::AssignResource => "op_assign_resource",
        OperationName::AssignTask => "op_assign_task",
        OperationName::AttachDiscoveryReceipt => "op_attach_discovery_receipt",
        OperationName::BeginSecretImport => "op_begin_secret_import",
        OperationName::BindRole => "op_bind_role",
        OperationName::BrowseResources => "op_browse_resources",
        OperationName::CancelAccountConnection => "op_cancel_account_connection",
        OperationName::CancelMission => "op_cancel_mission",
        OperationName::CancelRun => "op_cancel_run",
        OperationName::CompareContexts => "op_compare_contexts",
        OperationName::CompareReports => "op_compare_reports",
        OperationName::ConfigureGuard => "op_configure_guard",
        OperationName::ConfigureWatch => "op_configure_watch",
        OperationName::ConnectAccount => "op_connect_account",
        OperationName::CreateAgent => "op_create_agent",
        OperationName::CreateAutomationDraft => "op_create_automation_draft",
        OperationName::CreateGoal => "op_create_goal",
        OperationName::CreateGuidedSetupDraft => "op_create_guided_setup_draft",
        OperationName::CreateProject => "op_create_project",
        OperationName::CreateReportSnapshot => "op_create_report_snapshot",
        OperationName::CreateRoleDraft => "op_create_role_draft",
        OperationName::CreateRun => "op_create_run",
        OperationName::CreateSkillDraft => "op_create_skill_draft",
        OperationName::CreateWorkflowDraft => "op_create_workflow_draft",
        OperationName::DeclareWorkIntent => "op_declare_work_intent",
        OperationName::DeprecateAutomationVersion => "op_deprecate_automation_version",
        OperationName::DeprecateRoleVersion => "op_deprecate_role_version",
        OperationName::DeprecateSkillVersion => "op_deprecate_skill_version",
        OperationName::DisconnectAccount => "op_disconnect_account",
        OperationName::DiscoverResources => "op_discover_resources",
        OperationName::DiscoverTerminals => "op_discover_terminals",
        OperationName::DraftWorkflowFromIntent => "op_draft_workflow_from_intent",
        OperationName::EvaluateAutomationDraft => "op_evaluate_automation_draft",
        OperationName::ExportBundle => "op_export_bundle",
        OperationName::ExportReport => "op_export_report",
        OperationName::GetAccountConnection => "op_get_account_connection",
        OperationName::GetActivitySnapshot => "op_get_activity_snapshot",
        OperationName::GetAgent => "op_get_agent",
        OperationName::GetAutomationDataRevision => "op_get_automation_data_revision",
        OperationName::GetAutomationDraft => "op_get_automation_draft",
        OperationName::GetAutomationEvaluation => "op_get_automation_evaluation",
        OperationName::GetAutomationVersion => "op_get_automation_version",
        OperationName::GetBackupManifest => "op_get_backup_manifest",
        OperationName::GetBinding => "op_get_binding",
        OperationName::GetClientCapabilities => "op_get_client_capabilities",
        OperationName::GetCommandReceipt => "op_get_command_receipt",
        OperationName::GetConnectorAccount => "op_get_connector_account",
        OperationName::GetContextManifest => "op_get_context_manifest",
        OperationName::GetConversation => "op_get_conversation",
        OperationName::GetDaemonStatus => "op_get_daemon_status",
        OperationName::GetDecision => "op_get_decision",
        OperationName::GetDependency => "op_get_dependency",
        OperationName::GetDiscoveryReceipt => "op_get_discovery_receipt",
        OperationName::GetEvaluationReport => "op_get_evaluation_report",
        OperationName::GetGoal => "op_get_goal",
        OperationName::GetGuidedSetupDraft => "op_get_guided_setup_draft",
        OperationName::GetGuidedSetupValidation => "op_get_guided_setup_validation",
        OperationName::GetHealth => "op_get_health",
        OperationName::GetIntegration => "op_get_integration",
        OperationName::GetInvocation => "op_get_invocation",
        OperationName::GetInvocationManifest => "op_get_invocation_manifest",
        OperationName::GetMessage => "op_get_message",
        OperationName::GetMission => "op_get_mission",
        OperationName::GetOperation => "op_get_operation",
        OperationName::GetOverview => "op_get_overview",
        OperationName::GetProcess => "op_get_process",
        OperationName::GetProject => "op_get_project",
        OperationName::GetProviderProfile => "op_get_provider_profile",
        OperationName::GetReportSnapshot => "op_get_report_snapshot",
        OperationName::GetResource => "op_get_resource",
        OperationName::GetRoleDraft => "op_get_role_draft",
        OperationName::GetRoleVersion => "op_get_role_version",
        OperationName::GetRun => "op_get_run",
        OperationName::GetSecretReferenceStatus => "op_get_secret_reference_status",
        OperationName::GetSetupPreview => "op_get_setup_preview",
        OperationName::GetSkillDraft => "op_get_skill_draft",
        OperationName::GetSkillVersion => "op_get_skill_version",
        OperationName::GetSnapshot => "op_get_snapshot",
        OperationName::GetStateSnapshot => "op_get_state_snapshot",
        OperationName::GetVersionDiff => "op_get_version_diff",
        OperationName::GetWorkflowDraft => "op_get_workflow_draft",
        OperationName::GetWorkflowSimulation => "op_get_workflow_simulation",
        OperationName::GetWorkflowValidation => "op_get_workflow_validation",
        OperationName::GetWorkflowVersion => "op_get_workflow_version",
        OperationName::GetWorkspace => "op_get_workspace",
        OperationName::GetWorkspaceDiff => "op_get_workspace_diff",
        OperationName::GetWorktree => "op_get_worktree",
        OperationName::Hello => "op_hello",
        OperationName::ImportAutomationData => "op_import_automation_data",
        OperationName::InspectRecovery => "op_inspect_recovery",
        OperationName::LearnAutomation => "op_learn_automation",
        OperationName::ListAgents => "op_list_agents",
        OperationName::ListAlerts => "op_list_alerts",
        OperationName::ListAssignments => "op_list_assignments",
        OperationName::ListConnectorAccounts => "op_list_connector_accounts",
        OperationName::ListConversations => "op_list_conversations",
        OperationName::ListDecisions => "op_list_decisions",
        OperationName::ListDependencies => "op_list_dependencies",
        OperationName::ListGoals => "op_list_goals",
        OperationName::ListGuidedTemplates => "op_list_guided_templates",
        OperationName::ListInvocations => "op_list_invocations",
        OperationName::ListMissions => "op_list_missions",
        OperationName::ListProcesses => "op_list_processes",
        OperationName::ListProjects => "op_list_projects",
        OperationName::ListProviderProfiles => "op_list_provider_profiles",
        OperationName::ListReports => "op_list_reports",
        OperationName::ListRuns => "op_list_runs",
        OperationName::ListVersionUsages => "op_list_version_usages",
        OperationName::ListWorkflows => "op_list_workflows",
        OperationName::ListWorkspaces => "op_list_workspaces",
        OperationName::ListWorktrees => "op_list_worktrees",
        OperationName::NormalizeWorkflowDraft => "op_normalize_workflow_draft",
        OperationName::PauseMission => "op_pause_mission",
        OperationName::PauseRun => "op_pause_run",
        OperationName::PrepareIntegration => "op_prepare_integration",
        OperationName::PreviewResource => "op_preview_resource",
        OperationName::PublishAutomationVersion => "op_publish_automation_version",
        OperationName::PublishIntegration => "op_publish_integration",
        OperationName::PublishRoleVersion => "op_publish_role_version",
        OperationName::PublishSkillVersion => "op_publish_skill_version",
        OperationName::PublishWorkflowVersion => "op_publish_workflow_version",
        OperationName::PurgeHistory => "op_purge_history",
        OperationName::ReadArtifact => "op_read_artifact",
        OperationName::ReadEvidence => "op_read_evidence",
        OperationName::ReadGuardHealth => "op_read_guard_health",
        OperationName::ReadPolicySummary => "op_read_policy_summary",
        OperationName::ReadSettings => "op_read_settings",
        OperationName::ReadTerminalLog => "op_read_terminal_log",
        OperationName::RebuildIndex => "op_rebuild_index",
        OperationName::ReconcileAction => "op_reconcile_action",
        OperationName::ReconcileProcess => "op_reconcile_process",
        OperationName::RecordClaim => "op_record_claim",
        OperationName::RecordDeclassificationDecision => "op_record_declassification_decision",
        OperationName::RecordDiscoveryDecision => "op_record_discovery_decision",
        OperationName::RecordGoalDecision => "op_record_goal_decision",
        OperationName::RecordJudgment => "op_record_judgment",
        OperationName::RecordMissionDecision => "op_record_mission_decision",
        OperationName::RecordObservation => "op_record_observation",
        OperationName::RefreshResource => "op_refresh_resource",
        OperationName::ReleaseTerminal => "op_release_terminal",
        OperationName::RemoveAssignment => "op_remove_assignment",
        OperationName::RepairAutomation => "op_repair_automation",
        OperationName::RequestAgentReassignment => "op_request_agent_reassignment",
        OperationName::RequestBackup => "op_request_backup",
        OperationName::RequestContextCompaction => "op_request_context_compaction",
        OperationName::RequestCorrection => "op_request_correction",
        OperationName::RequestDependency => "op_request_dependency",
        OperationName::RequestInterruption => "op_request_interruption",
        OperationName::RequestSkillEvaluation => "op_request_skill_evaluation",
        OperationName::ResizeTerminal => "op_resize_terminal",
        OperationName::ResolveActionApproval => "op_resolve_action_approval",
        OperationName::ResolveActionOutcome => "op_resolve_action_outcome",
        OperationName::RestoreBackup => "op_restore_backup",
        OperationName::ResumeMission => "op_resume_mission",
        OperationName::ResumeRecoveredInvocation => "op_resume_recovered_invocation",
        OperationName::ResumeRun => "op_resume_run",
        OperationName::ResumeSubject => "op_resume_subject",
        OperationName::RetireWorktree => "op_retire_worktree",
        OperationName::ReviseGoal => "op_revise_goal",
        OperationName::ReviseMission => "op_revise_mission",
        OperationName::ReviseProject => "op_revise_project",
        OperationName::RevokeAutomationVersion => "op_revoke_automation_version",
        OperationName::RevokeRoleVersion => "op_revoke_role_version",
        OperationName::RevokeSecretReference => "op_revoke_secret_reference",
        OperationName::RevokeSkillVersion => "op_revoke_skill_version",
        OperationName::RevokeSubject => "op_revoke_subject",
        OperationName::SaveAutomationDraft => "op_save_automation_draft",
        OperationName::SaveGuidedSetupDraft => "op_save_guided_setup_draft",
        OperationName::SaveRoleDraft => "op_save_role_draft",
        OperationName::SaveSkillDraft => "op_save_skill_draft",
        OperationName::SaveWorkflowDraft => "op_save_workflow_draft",
        OperationName::SearchAutomations => "op_search_automations",
        OperationName::SearchConversations => "op_search_conversations",
        OperationName::SearchEvents => "op_search_events",
        OperationName::SearchKnowledge => "op_search_knowledge",
        OperationName::SearchResources => "op_search_resources",
        OperationName::SearchRoles => "op_search_roles",
        OperationName::SearchSkills => "op_search_skills",
        OperationName::SendHumanMessage => "op_send_human_message",
        OperationName::SendTerminalInput => "op_send_terminal_input",
        OperationName::SetPolicy => "op_set_policy",
        OperationName::SetProviderProfile => "op_set_provider_profile",
        OperationName::SetSecretReference => "op_set_secret_reference",
        OperationName::SetSettings => "op_set_settings",
        OperationName::SimulateWorkflow => "op_simulate_workflow",
        OperationName::StartRun => "op_start_run",
        OperationName::StopDaemon => "op_stop_daemon",
        OperationName::StopProcess => "op_stop_process",
        OperationName::SubscribeEvents => "op_subscribe_events",
        OperationName::SuspendSubject => "op_suspend_subject",
        OperationName::TestConnectorAccount => "op_test_connector_account",
        OperationName::TestProviderProfile => "op_test_provider_profile",
        OperationName::ValidateAutomationData => "op_validate_automation_data",
        OperationName::ValidateAutomationDraft => "op_validate_automation_draft",
        OperationName::ValidateBackup => "op_validate_backup",
        OperationName::ValidateGuidedSetup => "op_validate_guided_setup",
        OperationName::ValidateRole => "op_validate_role",
        OperationName::ValidateSkill => "op_validate_skill",
        OperationName::ValidateWorkflowDraft => "op_validate_workflow_draft",
        _ => "op_unknown",
    }
}

const PAR_ACTIVITY_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetActivitySnapshot,
        ipc_name: "op_get_activity_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchEvents,
        ipc_name: "op_search_events",
        kind: OperationKind::Query,
    },
];
const PAR_ACTIVITY_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetCommandReceipt,
        ipc_name: "op_get_command_receipt",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetOperation,
        ipc_name: "op_get_operation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetStateSnapshot,
        ipc_name: "op_get_state_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SubscribeEvents,
        ipc_name: "op_subscribe_events",
        kind: OperationKind::Stream,
    },
];
const PAR_ACTIVITY_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::DiscoverTerminals,
        ipc_name: "op_discover_terminals",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ExportBundle,
        ipc_name: "op_export_bundle",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetProcess,
        ipc_name: "op_get_process",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListProcesses,
        ipc_name: "op_list_processes",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadTerminalLog,
        ipc_name: "op_read_terminal_log",
        kind: OperationKind::Query,
    },
];
const PAR_ACTIVITY_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AcquireTerminal,
        ipc_name: "op_acquire_terminal",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReadTerminalLog,
        ipc_name: "op_read_terminal_log",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReconcileProcess,
        ipc_name: "op_reconcile_process",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReleaseTerminal,
        ipc_name: "op_release_terminal",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResizeTerminal,
        ipc_name: "op_resize_terminal",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SendTerminalInput,
        ipc_name: "op_send_terminal_input",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::StopProcess,
        ipc_name: "op_stop_process",
        kind: OperationKind::Command,
    },
];
const PAR_ACTIVITY_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetIntegration,
        ipc_name: "op_get_integration",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetProcess,
        ipc_name: "op_get_process",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetResource,
        ipc_name: "op_get_resource",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadEvidence,
        ipc_name: "op_read_evidence",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchEvents,
        ipc_name: "op_search_events",
        kind: OperationKind::Query,
    },
];
const PAR_AGENTS_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateAgent,
        ipc_name: "op_create_agent",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAgent,
        ipc_name: "op_get_agent",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetRoleVersion,
        ipc_name: "op_get_role_version",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSkillVersion,
        ipc_name: "op_get_skill_version",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListAgents,
        ipc_name: "op_list_agents",
        kind: OperationKind::Query,
    },
];
const PAR_AGENTS_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AssignTask,
        ipc_name: "op_assign_task",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAgent,
        ipc_name: "op_get_agent",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetInvocation,
        ipc_name: "op_get_invocation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListInvocations,
        ipc_name: "op_list_invocations",
        kind: OperationKind::Query,
    },
];
const PAR_AGENTS_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CompareContexts,
        ipc_name: "op_compare_contexts",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ExportBundle,
        ipc_name: "op_export_bundle",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetContextManifest,
        ipc_name: "op_get_context_manifest",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetInvocationManifest,
        ipc_name: "op_get_invocation_manifest",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RequestContextCompaction,
        ipc_name: "op_request_context_compaction",
        kind: OperationKind::Command,
    },
];
const PAR_AGENTS_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetConversation,
        ipc_name: "op_get_conversation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetMessage,
        ipc_name: "op_get_message",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SendHumanMessage,
        ipc_name: "op_send_human_message",
        kind: OperationKind::Command,
    },
];
const PAR_AGENTS_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetProcess,
        ipc_name: "op_get_process",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PauseMission,
        ipc_name: "op_pause_mission",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RequestAgentReassignment,
        ipc_name: "op_request_agent_reassignment",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RequestInterruption,
        ipc_name: "op_request_interruption",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResumeMission,
        ipc_name: "op_resume_mission",
        kind: OperationKind::Command,
    },
];
const PAR_AUTOMATION_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetAutomationVersion,
        ipc_name: "op_get_automation_version",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetVersionDiff,
        ipc_name: "op_get_version_diff",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListVersionUsages,
        ipc_name: "op_list_version_usages",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchAutomations,
        ipc_name: "op_search_automations",
        kind: OperationKind::Query,
    },
];
const PAR_AUTOMATION_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateAutomationDraft,
        ipc_name: "op_create_automation_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAutomationDraft,
        ipc_name: "op_get_automation_draft",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::LearnAutomation,
        ipc_name: "op_learn_automation",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SaveAutomationDraft,
        ipc_name: "op_save_automation_draft",
        kind: OperationKind::Command,
    },
];
const PAR_AUTOMATION_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetAutomationDataRevision,
        ipc_name: "op_get_automation_data_revision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ImportAutomationData,
        ipc_name: "op_import_automation_data",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateAutomationData,
        ipc_name: "op_validate_automation_data",
        kind: OperationKind::Command,
    },
];
const PAR_AUTOMATION_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::DeprecateAutomationVersion,
        ipc_name: "op_deprecate_automation_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::EvaluateAutomationDraft,
        ipc_name: "op_evaluate_automation_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAutomationEvaluation,
        ipc_name: "op_get_automation_evaluation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PublishAutomationVersion,
        ipc_name: "op_publish_automation_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RevokeAutomationVersion,
        ipc_name: "op_revoke_automation_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateAutomationDraft,
        ipc_name: "op_validate_automation_draft",
        kind: OperationKind::Command,
    },
];
const PAR_AUTOMATION_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CancelRun,
        ipc_name: "op_cancel_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CreateRun,
        ipc_name: "op_create_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAutomationDataRevision,
        ipc_name: "op_get_automation_data_revision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetRun,
        ipc_name: "op_get_run",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PauseRun,
        ipc_name: "op_pause_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReconcileAction,
        ipc_name: "op_reconcile_action",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResolveActionOutcome,
        ipc_name: "op_resolve_action_outcome",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResumeRun,
        ipc_name: "op_resume_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::StartRun,
        ipc_name: "op_start_run",
        kind: OperationKind::Command,
    },
];
const PAR_AUTOMATION_06_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateReportSnapshot,
        ipc_name: "op_create_report_snapshot",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CreateRun,
        ipc_name: "op_create_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ExportReport,
        ipc_name: "op_export_report",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAutomationEvaluation,
        ipc_name: "op_get_automation_evaluation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetReportSnapshot,
        ipc_name: "op_get_report_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetRun,
        ipc_name: "op_get_run",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetVersionDiff,
        ipc_name: "op_get_version_diff",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadArtifact,
        ipc_name: "op_read_artifact",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadEvidence,
        ipc_name: "op_read_evidence",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReconcileAction,
        ipc_name: "op_reconcile_action",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RepairAutomation,
        ipc_name: "op_repair_automation",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResolveActionOutcome,
        ipc_name: "op_resolve_action_outcome",
        kind: OperationKind::Command,
    },
];
const PAR_CONVERSATIONS_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetConversation,
        ipc_name: "op_get_conversation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListConversations,
        ipc_name: "op_list_conversations",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchConversations,
        ipc_name: "op_search_conversations",
        kind: OperationKind::Query,
    },
];
const PAR_CONVERSATIONS_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetMessage,
        ipc_name: "op_get_message",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SendHumanMessage,
        ipc_name: "op_send_human_message",
        kind: OperationKind::Command,
    },
];
const PAR_CONVERSATIONS_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetDecision,
        ipc_name: "op_get_decision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetReportSnapshot,
        ipc_name: "op_get_report_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetResource,
        ipc_name: "op_get_resource",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadEvidence,
        ipc_name: "op_read_evidence",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SendHumanMessage,
        ipc_name: "op_send_human_message",
        kind: OperationKind::Command,
    },
];
const PAR_CONVERSATIONS_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetDecision,
        ipc_name: "op_get_decision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListDecisions,
        ipc_name: "op_list_decisions",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordGoalDecision,
        ipc_name: "op_record_goal_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RecordMissionDecision,
        ipc_name: "op_record_mission_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReviseMission,
        ipc_name: "op_revise_mission",
        kind: OperationKind::Command,
    },
];
const PAR_CONVERSATIONS_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetCommandReceipt,
        ipc_name: "op_get_command_receipt",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetMessage,
        ipc_name: "op_get_message",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SendHumanMessage,
        ipc_name: "op_send_human_message",
        kind: OperationKind::Command,
    },
];
const PAR_KNOWLEDGE_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::DiscoverResources,
        ipc_name: "op_discover_resources",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SearchKnowledge,
        ipc_name: "op_search_knowledge",
        kind: OperationKind::Query,
    },
];
const PAR_KNOWLEDGE_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::DeclareWorkIntent,
        ipc_name: "op_declare_work_intent",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetDependency,
        ipc_name: "op_get_dependency",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListDependencies,
        ipc_name: "op_list_dependencies",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchKnowledge,
        ipc_name: "op_search_knowledge",
        kind: OperationKind::Query,
    },
];
const PAR_KNOWLEDGE_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::BrowseResources,
        ipc_name: "op_browse_resources",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetResource,
        ipc_name: "op_get_resource",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PreviewResource,
        ipc_name: "op_preview_resource",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadArtifact,
        ipc_name: "op_read_artifact",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchResources,
        ipc_name: "op_search_resources",
        kind: OperationKind::Query,
    },
];
const PAR_KNOWLEDGE_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AssignDocumentScope,
        ipc_name: "op_assign_document_scope",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::AssignResource,
        ipc_name: "op_assign_resource",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ConfigureWatch,
        ipc_name: "op_configure_watch",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ListAssignments,
        ipc_name: "op_list_assignments",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RefreshResource,
        ipc_name: "op_refresh_resource",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RemoveAssignment,
        ipc_name: "op_remove_assignment",
        kind: OperationKind::Command,
    },
];
const PAR_KNOWLEDGE_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AttachDiscoveryReceipt,
        ipc_name: "op_attach_discovery_receipt",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CompareContexts,
        ipc_name: "op_compare_contexts",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetContextManifest,
        ipc_name: "op_get_context_manifest",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetDiscoveryReceipt,
        ipc_name: "op_get_discovery_receipt",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadArtifact,
        ipc_name: "op_read_artifact",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordDiscoveryDecision,
        ipc_name: "op_record_discovery_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RequestDependency,
        ipc_name: "op_request_dependency",
        kind: OperationKind::Command,
    },
];
const PAR_LOCAL_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetProviderProfile,
        ipc_name: "op_get_provider_profile",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListProviderProfiles,
        ipc_name: "op_list_provider_profiles",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadSettings,
        ipc_name: "op_read_settings",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SetProviderProfile,
        ipc_name: "op_set_provider_profile",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::TestProviderProfile,
        ipc_name: "op_test_provider_profile",
        kind: OperationKind::Command,
    },
];
const PAR_ONBOARDING_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::ApplyGuidedSetup,
        ipc_name: "op_apply_guided_setup",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CreateGuidedSetupDraft,
        ipc_name: "op_create_guided_setup_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetGuidedSetupDraft,
        ipc_name: "op_get_guided_setup_draft",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetGuidedSetupValidation,
        ipc_name: "op_get_guided_setup_validation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetOverview,
        ipc_name: "op_get_overview",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSetupPreview,
        ipc_name: "op_get_setup_preview",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListGuidedTemplates,
        ipc_name: "op_list_guided_templates",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SaveGuidedSetupDraft,
        ipc_name: "op_save_guided_setup_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateGuidedSetup,
        ipc_name: "op_validate_guided_setup",
        kind: OperationKind::Command,
    },
];
const PAR_OVERVIEW_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateProject,
        ipc_name: "op_create_project",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetGoal,
        ipc_name: "op_get_goal",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetMission,
        ipc_name: "op_get_mission",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetOverview,
        ipc_name: "op_get_overview",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetProject,
        ipc_name: "op_get_project",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetStateSnapshot,
        ipc_name: "op_get_state_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListGoals,
        ipc_name: "op_list_goals",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListMissions,
        ipc_name: "op_list_missions",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListProjects,
        ipc_name: "op_list_projects",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReviseProject,
        ipc_name: "op_revise_project",
        kind: OperationKind::Command,
    },
];
const PAR_OVERVIEW_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateGoal,
        ipc_name: "op_create_goal",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetGoal,
        ipc_name: "op_get_goal",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordGoalDecision,
        ipc_name: "op_record_goal_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReviseGoal,
        ipc_name: "op_revise_goal",
        kind: OperationKind::Command,
    },
];
const PAR_OVERVIEW_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AssignMission,
        ipc_name: "op_assign_mission",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetMission,
        ipc_name: "op_get_mission",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListDependencies,
        ipc_name: "op_list_dependencies",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordMissionDecision,
        ipc_name: "op_record_mission_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReviseMission,
        ipc_name: "op_revise_mission",
        kind: OperationKind::Command,
    },
];
const PAR_OVERVIEW_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CancelMission,
        ipc_name: "op_cancel_mission",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetCommandReceipt,
        ipc_name: "op_get_command_receipt",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetOperation,
        ipc_name: "op_get_operation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PauseMission,
        ipc_name: "op_pause_mission",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResumeMission,
        ipc_name: "op_resume_mission",
        kind: OperationKind::Command,
    },
];
const PAR_OVERVIEW_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetCommandReceipt,
        ipc_name: "op_get_command_receipt",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetDecision,
        ipc_name: "op_get_decision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetOperation,
        ipc_name: "op_get_operation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListAlerts,
        ipc_name: "op_list_alerts",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListDecisions,
        ipc_name: "op_list_decisions",
        kind: OperationKind::Query,
    },
];
const PAR_REPORTS_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetGoal,
        ipc_name: "op_get_goal",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetMission,
        ipc_name: "op_get_mission",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetReportSnapshot,
        ipc_name: "op_get_report_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListReports,
        ipc_name: "op_list_reports",
        kind: OperationKind::Query,
    },
];
const PAR_REPORTS_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetDecision,
        ipc_name: "op_get_decision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetReportSnapshot,
        ipc_name: "op_get_report_snapshot",
        kind: OperationKind::Query,
    },
];
const PAR_REPORTS_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CompareReports,
        ipc_name: "op_compare_reports",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetDecision,
        ipc_name: "op_get_decision",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetVersionDiff,
        ipc_name: "op_get_version_diff",
        kind: OperationKind::Query,
    },
];
const PAR_REPORTS_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetResource,
        ipc_name: "op_get_resource",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadArtifact,
        ipc_name: "op_read_artifact",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadEvidence,
        ipc_name: "op_read_evidence",
        kind: OperationKind::Query,
    },
];
const PAR_REPORTS_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateReportSnapshot,
        ipc_name: "op_create_report_snapshot",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ExportBundle,
        ipc_name: "op_export_bundle",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ExportReport,
        ipc_name: "op_export_report",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReadArtifact,
        ipc_name: "op_read_artifact",
        kind: OperationKind::Query,
    },
];
const PAR_SETTINGS_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::BeginSecretImport,
        ipc_name: "op_begin_secret_import",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetProviderProfile,
        ipc_name: "op_get_provider_profile",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSecretReferenceStatus,
        ipc_name: "op_get_secret_reference_status",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListProviderProfiles,
        ipc_name: "op_list_provider_profiles",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RevokeSecretReference,
        ipc_name: "op_revoke_secret_reference",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SetProviderProfile,
        ipc_name: "op_set_provider_profile",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SetSecretReference,
        ipc_name: "op_set_secret_reference",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::TestProviderProfile,
        ipc_name: "op_test_provider_profile",
        kind: OperationKind::Command,
    },
];
const PAR_SETTINGS_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CancelAccountConnection,
        ipc_name: "op_cancel_account_connection",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ConnectAccount,
        ipc_name: "op_connect_account",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::DisconnectAccount,
        ipc_name: "op_disconnect_account",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetAccountConnection,
        ipc_name: "op_get_account_connection",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetConnectorAccount,
        ipc_name: "op_get_connector_account",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListConnectorAccounts,
        ipc_name: "op_list_connector_accounts",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::TestConnectorAccount,
        ipc_name: "op_test_connector_account",
        kind: OperationKind::Command,
    },
];
const PAR_SETTINGS_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::ConfigureGuard,
        ipc_name: "op_configure_guard",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReadGuardHealth,
        ipc_name: "op_read_guard_health",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadPolicySummary,
        ipc_name: "op_read_policy_summary",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordDeclassificationDecision,
        ipc_name: "op_record_declassification_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResolveActionApproval,
        ipc_name: "op_resolve_action_approval",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResumeSubject,
        ipc_name: "op_resume_subject",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RevokeSubject,
        ipc_name: "op_revoke_subject",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SetPolicy,
        ipc_name: "op_set_policy",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SuspendSubject,
        ipc_name: "op_suspend_subject",
        kind: OperationKind::Command,
    },
];
const PAR_SETTINGS_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetClientCapabilities,
        ipc_name: "op_get_client_capabilities",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadSettings,
        ipc_name: "op_read_settings",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SetProviderProfile,
        ipc_name: "op_set_provider_profile",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SetSettings,
        ipc_name: "op_set_settings",
        kind: OperationKind::Command,
    },
];
const PAR_SETTINGS_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AcquireTerminal,
        ipc_name: "op_acquire_terminal",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetBackupManifest,
        ipc_name: "op_get_backup_manifest",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetDaemonStatus,
        ipc_name: "op_get_daemon_status",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetHealth,
        ipc_name: "op_get_health",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::InspectRecovery,
        ipc_name: "op_inspect_recovery",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PurgeHistory,
        ipc_name: "op_purge_history",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReadSettings,
        ipc_name: "op_read_settings",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RebuildIndex,
        ipc_name: "op_rebuild_index",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ReconcileAction,
        ipc_name: "op_reconcile_action",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RequestBackup,
        ipc_name: "op_request_backup",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResolveActionOutcome,
        ipc_name: "op_resolve_action_outcome",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RestoreBackup,
        ipc_name: "op_restore_backup",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResumeRecoveredInvocation,
        ipc_name: "op_resume_recovered_invocation",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SetSettings,
        ipc_name: "op_set_settings",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::StopDaemon,
        ipc_name: "op_stop_daemon",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateBackup,
        ipc_name: "op_validate_backup",
        kind: OperationKind::Command,
    },
];
const PAR_SKILLS_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetRoleVersion,
        ipc_name: "op_get_role_version",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetSkillVersion,
        ipc_name: "op_get_skill_version",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListVersionUsages,
        ipc_name: "op_list_version_usages",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchRoles,
        ipc_name: "op_search_roles",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SearchSkills,
        ipc_name: "op_search_skills",
        kind: OperationKind::Query,
    },
];
const PAR_SKILLS_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AttachDiscoveryReceipt,
        ipc_name: "op_attach_discovery_receipt",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CreateSkillDraft,
        ipc_name: "op_create_skill_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::DiscoverResources,
        ipc_name: "op_discover_resources",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetSkillDraft,
        ipc_name: "op_get_skill_draft",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordDiscoveryDecision,
        ipc_name: "op_record_discovery_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::SaveSkillDraft,
        ipc_name: "op_save_skill_draft",
        kind: OperationKind::Command,
    },
];
const PAR_SKILLS_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateRoleDraft,
        ipc_name: "op_create_role_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetRoleDraft,
        ipc_name: "op_get_role_draft",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SaveRoleDraft,
        ipc_name: "op_save_role_draft",
        kind: OperationKind::Command,
    },
];
const PAR_SKILLS_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetEvaluationReport,
        ipc_name: "op_get_evaluation_report",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetVersionDiff,
        ipc_name: "op_get_version_diff",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RequestSkillEvaluation,
        ipc_name: "op_request_skill_evaluation",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateRole,
        ipc_name: "op_validate_role",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateSkill,
        ipc_name: "op_validate_skill",
        kind: OperationKind::Command,
    },
];
const PAR_SKILLS_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::DeprecateRoleVersion,
        ipc_name: "op_deprecate_role_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::DeprecateSkillVersion,
        ipc_name: "op_deprecate_skill_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ExportBundle,
        ipc_name: "op_export_bundle",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ListVersionUsages,
        ipc_name: "op_list_version_usages",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PublishRoleVersion,
        ipc_name: "op_publish_role_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::PublishSkillVersion,
        ipc_name: "op_publish_skill_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RevokeRoleVersion,
        ipc_name: "op_revoke_role_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RevokeSkillVersion,
        ipc_name: "op_revoke_skill_version",
        kind: OperationKind::Command,
    },
];
const PAR_WORKFLOWS_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetVersionDiff,
        ipc_name: "op_get_version_diff",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetWorkflowVersion,
        ipc_name: "op_get_workflow_version",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListVersionUsages,
        ipc_name: "op_list_version_usages",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListWorkflows,
        ipc_name: "op_list_workflows",
        kind: OperationKind::Query,
    },
];
const PAR_WORKFLOWS_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::CreateWorkflowDraft,
        ipc_name: "op_create_workflow_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::DraftWorkflowFromIntent,
        ipc_name: "op_draft_workflow_from_intent",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetWorkflowDraft,
        ipc_name: "op_get_workflow_draft",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ReadArtifact,
        ipc_name: "op_read_artifact",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SaveWorkflowDraft,
        ipc_name: "op_save_workflow_draft",
        kind: OperationKind::Command,
    },
];
const PAR_WORKFLOWS_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetWorkflowValidation,
        ipc_name: "op_get_workflow_validation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::NormalizeWorkflowDraft,
        ipc_name: "op_normalize_workflow_draft",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ValidateWorkflowDraft,
        ipc_name: "op_validate_workflow_draft",
        kind: OperationKind::Command,
    },
];
const PAR_WORKFLOWS_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetWorkflowSimulation,
        ipc_name: "op_get_workflow_simulation",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::SimulateWorkflow,
        ipc_name: "op_simulate_workflow",
        kind: OperationKind::Command,
    },
];
const PAR_WORKFLOWS_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::AcceptStep,
        ipc_name: "op_accept_step",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::BindRole,
        ipc_name: "op_bind_role",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CancelRun,
        ipc_name: "op_cancel_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::CreateRun,
        ipc_name: "op_create_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetBinding,
        ipc_name: "op_get_binding",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetRun,
        ipc_name: "op_get_run",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListRuns,
        ipc_name: "op_list_runs",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PauseRun,
        ipc_name: "op_pause_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::PublishWorkflowVersion,
        ipc_name: "op_publish_workflow_version",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RequestCorrection,
        ipc_name: "op_request_correction",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::ResumeRun,
        ipc_name: "op_resume_run",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::StartRun,
        ipc_name: "op_start_run",
        kind: OperationKind::Command,
    },
];
const PAR_WORKSPACES_01_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetDependency,
        ipc_name: "op_get_dependency",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetWorkspace,
        ipc_name: "op_get_workspace",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListDependencies,
        ipc_name: "op_list_dependencies",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListWorkspaces,
        ipc_name: "op_list_workspaces",
        kind: OperationKind::Query,
    },
];
const PAR_WORKSPACES_02_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetWorkspace,
        ipc_name: "op_get_workspace",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetWorktree,
        ipc_name: "op_get_worktree",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::ListWorktrees,
        ipc_name: "op_list_worktrees",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RetireWorktree,
        ipc_name: "op_retire_worktree",
        kind: OperationKind::Command,
    },
];
const PAR_WORKSPACES_03_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetSnapshot,
        ipc_name: "op_get_snapshot",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::GetWorkspaceDiff,
        ipc_name: "op_get_workspace_diff",
        kind: OperationKind::Query,
    },
];
const PAR_WORKSPACES_04_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::GetIntegration,
        ipc_name: "op_get_integration",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::PrepareIntegration,
        ipc_name: "op_prepare_integration",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::PublishIntegration,
        ipc_name: "op_publish_integration",
        kind: OperationKind::Command,
    },
];
const PAR_WORKSPACES_05_OPS: &[ParityOperation] = &[
    ParityOperation {
        operation: OperationName::DiscoverResources,
        ipc_name: "op_discover_resources",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::GetDependency,
        ipc_name: "op_get_dependency",
        kind: OperationKind::Query,
    },
    ParityOperation {
        operation: OperationName::RecordDiscoveryDecision,
        ipc_name: "op_record_discovery_decision",
        kind: OperationKind::Command,
    },
    ParityOperation {
        operation: OperationName::RequestDependency,
        ipc_name: "op_request_dependency",
        kind: OperationKind::Command,
    },
];

/// Registre complet des 58 groupes `PAR-*` vers les 10 espaces TUI et leurs opérations `IPC`.
pub const PARITY_GROUPS: &[ParityGroup] = &[
    ParityGroup {
        id: "PAR-ACTIVITY-01",
        space: Space::Activity,
        domain: "Terminals",
        shortcut: "8",
        palette_label: "Timeline causale et recherche événements",
        primary_operation: OperationName::GetActivitySnapshot,
        operations: PAR_ACTIVITY_01_OPS,
    },
    ParityGroup {
        id: "PAR-ACTIVITY-02",
        space: Space::Activity,
        domain: "Terminals",
        shortcut: "8",
        palette_label: "Suivre flux événements, curseur et reçus",
        primary_operation: OperationName::SubscribeEvents,
        operations: PAR_ACTIVITY_02_OPS,
    },
    ParityGroup {
        id: "PAR-ACTIVITY-03",
        space: Space::Activity,
        domain: "Terminals",
        shortcut: "8",
        palette_label: "Pool terminaux, processus et logs paginés",
        primary_operation: OperationName::ListProcesses,
        operations: PAR_ACTIVITY_03_OPS,
    },
    ParityGroup {
        id: "PAR-ACTIVITY-04",
        space: Space::Activity,
        domain: "Terminals",
        shortcut: "8",
        palette_label: "Acquérir lease PTY, redimensionner ou stopper",
        primary_operation: OperationName::AcquireTerminal,
        operations: PAR_ACTIVITY_04_OPS,
    },
    ParityGroup {
        id: "PAR-ACTIVITY-05",
        space: Space::Activity,
        domain: "Terminals",
        shortcut: "8",
        palette_label: "Inspecter intégration, preuve et audit",
        primary_operation: OperationName::ReadEvidence,
        operations: PAR_ACTIVITY_05_OPS,
    },
    ParityGroup {
        id: "PAR-AGENTS-01",
        space: Space::Agents,
        domain: "Agents",
        shortcut: "3",
        palette_label: "Hiérarchie N+2/N+1/N et création d'agent",
        primary_operation: OperationName::ListAgents,
        operations: PAR_AGENTS_01_OPS,
    },
    ParityGroup {
        id: "PAR-AGENTS-02",
        space: Space::Agents,
        domain: "Agents",
        shortcut: "3",
        palette_label: "File d'invocations, tentatives et tâches",
        primary_operation: OperationName::ListInvocations,
        operations: PAR_AGENTS_02_OPS,
    },
    ParityGroup {
        id: "PAR-AGENTS-03",
        space: Space::Agents,
        domain: "Agents",
        shortcut: "3",
        palette_label: "Manifeste contexte autorisé et compactions",
        primary_operation: OperationName::GetContextManifest,
        operations: PAR_AGENTS_03_OPS,
    },
    ParityGroup {
        id: "PAR-AGENTS-04",
        space: Space::Agents,
        domain: "Agents",
        shortcut: "3",
        palette_label: "Messagerie directe agent et visibilité N+2",
        primary_operation: OperationName::SendHumanMessage,
        operations: PAR_AGENTS_04_OPS,
    },
    ParityGroup {
        id: "PAR-AGENTS-05",
        space: Space::Agents,
        domain: "Agents",
        shortcut: "3",
        palette_label: "Interruption, réaffectation et pause agent",
        primary_operation: OperationName::RequestInterruption,
        operations: PAR_AGENTS_05_OPS,
    },
    ParityGroup {
        id: "PAR-AUTOMATION-01",
        space: Space::Workflows,
        domain: "Automations",
        shortcut: "v",
        palette_label: "Catalogue procédures F019 et versions",
        primary_operation: OperationName::SearchAutomations,
        operations: PAR_AUTOMATION_01_OPS,
    },
    ParityGroup {
        id: "PAR-AUTOMATION-02",
        space: Space::Workflows,
        domain: "Automations",
        shortcut: "v",
        palette_label: "Draft procédure et apprentissage borné",
        primary_operation: OperationName::CreateAutomationDraft,
        operations: PAR_AUTOMATION_02_OPS,
    },
    ParityGroup {
        id: "PAR-AUTOMATION-03",
        space: Space::Workflows,
        domain: "Automations",
        shortcut: "v",
        palette_label: "Importer et valider données CSV",
        primary_operation: OperationName::ImportAutomationData,
        operations: PAR_AUTOMATION_03_OPS,
    },
    ParityGroup {
        id: "PAR-AUTOMATION-04",
        space: Space::Workflows,
        domain: "Automations",
        shortcut: "v",
        palette_label: "Évaluer dry-run, publier ou révoquer",
        primary_operation: OperationName::EvaluateAutomationDraft,
        operations: PAR_AUTOMATION_04_OPS,
    },
    ParityGroup {
        id: "PAR-AUTOMATION-05",
        space: Space::Activity,
        domain: "Terminals",
        shortcut: "8",
        palette_label: "Suivre run automatisation et réconcilier",
        primary_operation: OperationName::ReconcileAction,
        operations: PAR_AUTOMATION_05_OPS,
    },
    ParityGroup {
        id: "PAR-AUTOMATION-06",
        space: Space::Reports,
        domain: "Automations",
        shortcut: "9",
        palette_label: "Résultats par ligne et réparation mandatée",
        primary_operation: OperationName::RepairAutomation,
        operations: PAR_AUTOMATION_06_OPS,
    },
    ParityGroup {
        id: "PAR-CONVERSATIONS-01",
        space: Space::Conversations,
        domain: "Missions",
        shortcut: "4",
        palette_label: "Threads N+2/N+1 et recherche conversations",
        primary_operation: OperationName::ListConversations,
        operations: PAR_CONVERSATIONS_01_OPS,
    },
    ParityGroup {
        id: "PAR-CONVERSATIONS-02",
        space: Space::Conversations,
        domain: "Missions",
        shortcut: "4",
        palette_label: "Composer un message humain structuré",
        primary_operation: OperationName::SendHumanMessage,
        operations: PAR_CONVERSATIONS_02_OPS,
    },
    ParityGroup {
        id: "PAR-CONVERSATIONS-03",
        space: Space::Conversations,
        domain: "Missions",
        shortcut: "4",
        palette_label: "Citer preuve, rapport ou décision",
        primary_operation: OperationName::GetDecision,
        operations: PAR_CONVERSATIONS_03_OPS,
    },
    ParityGroup {
        id: "PAR-CONVERSATIONS-04",
        space: Space::Conversations,
        domain: "Missions",
        shortcut: "4",
        palette_label: "Réviser mission et enregistrer décision",
        primary_operation: OperationName::ListDecisions,
        operations: PAR_CONVERSATIONS_04_OPS,
    },
    ParityGroup {
        id: "PAR-CONVERSATIONS-05",
        space: Space::Conversations,
        domain: "Missions",
        shortcut: "4",
        palette_label: "Conserver brouillon et inspecter reçu",
        primary_operation: OperationName::GetCommandReceipt,
        operations: PAR_CONVERSATIONS_05_OPS,
    },
    ParityGroup {
        id: "PAR-KNOWLEDGE-01",
        space: Space::Knowledge,
        domain: "Knowledge",
        shortcut: "7",
        palette_label: "Rechercher index connaissance et découvrir",
        primary_operation: OperationName::SearchKnowledge,
        operations: PAR_KNOWLEDGE_01_OPS,
    },
    ParityGroup {
        id: "PAR-KNOWLEDGE-02",
        space: Space::Knowledge,
        domain: "Knowledge",
        shortcut: "7",
        palette_label: "Déclarer intention et inspecter symboles",
        primary_operation: OperationName::DeclareWorkIntent,
        operations: PAR_KNOWLEDGE_02_OPS,
    },
    ParityGroup {
        id: "PAR-KNOWLEDGE-03",
        space: Space::Knowledge,
        domain: "Knowledge",
        shortcut: "7",
        palette_label: "Explorer et prévisualiser documents liés",
        primary_operation: OperationName::BrowseResources,
        operations: PAR_KNOWLEDGE_03_OPS,
    },
    ParityGroup {
        id: "PAR-KNOWLEDGE-04",
        space: Space::Knowledge,
        domain: "Knowledge",
        shortcut: "7",
        palette_label: "Gérer Pin, Scope, Watch et affectations",
        primary_operation: OperationName::ListAssignments,
        operations: PAR_KNOWLEDGE_04_OPS,
    },
    ParityGroup {
        id: "PAR-KNOWLEDGE-05",
        space: Space::Knowledge,
        domain: "Knowledge",
        shortcut: "7",
        palette_label: "Enregistrer DiscoveryReceipt reuse/create",
        primary_operation: OperationName::RecordDiscoveryDecision,
        operations: PAR_KNOWLEDGE_05_OPS,
    },
    ParityGroup {
        id: "PAR-LOCAL-01",
        space: Space::Settings,
        domain: "Settings",
        shortcut: "0",
        palette_label: "Modèles locaux LM Studio/Ollama/llama.cpp",
        primary_operation: OperationName::ListProviderProfiles,
        operations: PAR_LOCAL_01_OPS,
    },
    ParityGroup {
        id: "PAR-ONBOARDING-01",
        space: Space::Overview,
        domain: "Overview",
        shortcut: "g",
        palette_label: "Démarrage guidé Q-20 (templates et aperçu)",
        primary_operation: OperationName::ListGuidedTemplates,
        operations: PAR_ONBOARDING_01_OPS,
    },
    ParityGroup {
        id: "PAR-OVERVIEW-01",
        space: Space::Overview,
        domain: "Overview",
        shortcut: "1",
        palette_label: "Projets, goals et missions (vue globale)",
        primary_operation: OperationName::GetOverview,
        operations: PAR_OVERVIEW_01_OPS,
    },
    ParityGroup {
        id: "PAR-OVERVIEW-02",
        space: Space::Overview,
        domain: "Overview",
        shortcut: "1",
        palette_label: "Créer, réviser ou clôturer un goal",
        primary_operation: OperationName::CreateGoal,
        operations: PAR_OVERVIEW_02_OPS,
    },
    ParityGroup {
        id: "PAR-OVERVIEW-03",
        space: Space::Overview,
        domain: "Overview",
        shortcut: "1",
        palette_label: "Affecter, réviser ou décider une mission",
        primary_operation: OperationName::AssignMission,
        operations: PAR_OVERVIEW_03_OPS,
    },
    ParityGroup {
        id: "PAR-OVERVIEW-04",
        space: Space::Overview,
        domain: "Overview",
        shortcut: "1",
        palette_label: "Pause, reprise ou annulation de mission",
        primary_operation: OperationName::PauseMission,
        operations: PAR_OVERVIEW_04_OPS,
    },
    ParityGroup {
        id: "PAR-OVERVIEW-05",
        space: Space::Overview,
        domain: "Overview",
        shortcut: "1",
        palette_label: "Alertes bloquantes, décisions et reçus",
        primary_operation: OperationName::ListAlerts,
        operations: PAR_OVERVIEW_05_OPS,
    },
    ParityGroup {
        id: "PAR-REPORTS-01",
        space: Space::Reports,
        domain: "Reports",
        shortcut: "9",
        palette_label: "Lister rapports N/N+1/N+2 et résultats",
        primary_operation: OperationName::ListReports,
        operations: PAR_REPORTS_01_OPS,
    },
    ParityGroup {
        id: "PAR-REPORTS-02",
        space: Space::Reports,
        domain: "Reports",
        shortcut: "9",
        palette_label: "Lire rapport complet, OK/KO et incidents",
        primary_operation: OperationName::GetReportSnapshot,
        operations: PAR_REPORTS_02_OPS,
    },
    ParityGroup {
        id: "PAR-REPORTS-03",
        space: Space::Reports,
        domain: "Reports",
        shortcut: "9",
        palette_label: "Comparer rapports, diffs et décisions",
        primary_operation: OperationName::CompareReports,
        operations: PAR_REPORTS_03_OPS,
    },
    ParityGroup {
        id: "PAR-REPORTS-04",
        space: Space::Reports,
        domain: "Reports",
        shortcut: "9",
        palette_label: "Inspecter preuves, artefacts et fraîcheur",
        primary_operation: OperationName::ReadEvidence,
        operations: PAR_REPORTS_04_OPS,
    },
    ParityGroup {
        id: "PAR-REPORTS-05",
        space: Space::Reports,
        domain: "Reports",
        shortcut: "9",
        palette_label: "Créer snapshot rapport et exporter bundle",
        primary_operation: OperationName::ExportReport,
        operations: PAR_REPORTS_05_OPS,
    },
    ParityGroup {
        id: "PAR-SETTINGS-01",
        space: Space::Settings,
        domain: "Settings",
        shortcut: "0",
        palette_label: "Profils fournisseurs et import secret masqué",
        primary_operation: OperationName::BeginSecretImport,
        operations: PAR_SETTINGS_01_OPS,
    },
    ParityGroup {
        id: "PAR-SETTINGS-02",
        space: Space::Settings,
        domain: "Connectors",
        shortcut: "0",
        palette_label: "Connecteurs Drive/OneDrive/Notion et OAuth",
        primary_operation: OperationName::ListConnectorAccounts,
        operations: PAR_SETTINGS_02_OPS,
    },
    ParityGroup {
        id: "PAR-SETTINGS-03",
        space: Space::Settings,
        domain: "Settings",
        shortcut: "0",
        palette_label: "Politiques, AI-Guard et approbations",
        primary_operation: OperationName::ReadGuardHealth,
        operations: PAR_SETTINGS_03_OPS,
    },
    ParityGroup {
        id: "PAR-SETTINGS-04",
        space: Space::Settings,
        domain: "Settings",
        shortcut: "0",
        palette_label: "Limites pool 5/50, réserve et préférences",
        primary_operation: OperationName::ReadSettings,
        operations: PAR_SETTINGS_04_OPS,
    },
    ParityGroup {
        id: "PAR-SETTINGS-05",
        space: Space::Settings,
        domain: "Settings",
        shortcut: "0",
        palette_label: "Rétention, sauvegardes, reprise et daemon",
        primary_operation: OperationName::GetDaemonStatus,
        operations: PAR_SETTINGS_05_OPS,
    },
    ParityGroup {
        id: "PAR-SKILLS-01",
        space: Space::Skills,
        domain: "Studio",
        shortcut: "6",
        palette_label: "Registre versionné Skills et Rôles",
        primary_operation: OperationName::SearchSkills,
        operations: PAR_SKILLS_01_OPS,
    },
    ParityGroup {
        id: "PAR-SKILLS-02",
        space: Space::Skills,
        domain: "Studio",
        shortcut: "6",
        palette_label: "Éditer brouillon SKILL et discovery",
        primary_operation: OperationName::CreateSkillDraft,
        operations: PAR_SKILLS_02_OPS,
    },
    ParityGroup {
        id: "PAR-SKILLS-03",
        space: Space::Skills,
        domain: "Studio",
        shortcut: "6",
        palette_label: "Composer et sauvegarder un Rôle",
        primary_operation: OperationName::CreateRoleDraft,
        operations: PAR_SKILLS_03_OPS,
    },
    ParityGroup {
        id: "PAR-SKILLS-04",
        space: Space::Skills,
        domain: "Studio",
        shortcut: "6",
        palette_label: "Valider contrats, évaluer et comparer",
        primary_operation: OperationName::ValidateSkill,
        operations: PAR_SKILLS_04_OPS,
    },
    ParityGroup {
        id: "PAR-SKILLS-05",
        space: Space::Skills,
        domain: "Studio",
        shortcut: "6",
        palette_label: "Publier, déprécier, révoquer ou exporter",
        primary_operation: OperationName::PublishSkillVersion,
        operations: PAR_SKILLS_05_OPS,
    },
    ParityGroup {
        id: "PAR-WORKFLOWS-01",
        space: Space::Workflows,
        domain: "Workflows",
        shortcut: "5",
        palette_label: "Catalogue workflows, versions et usages",
        primary_operation: OperationName::ListWorkflows,
        operations: PAR_WORKFLOWS_01_OPS,
    },
    ParityGroup {
        id: "PAR-WORKFLOWS-02",
        space: Space::Workflows,
        domain: "Workflows",
        shortcut: "5",
        palette_label: "Éditer brouillon workflow et filiation",
        primary_operation: OperationName::CreateWorkflowDraft,
        operations: PAR_WORKFLOWS_02_OPS,
    },
    ParityGroup {
        id: "PAR-WORKFLOWS-03",
        space: Space::Workflows,
        domain: "Workflows",
        shortcut: "5",
        palette_label: "Valider et normaliser AST workflow",
        primary_operation: OperationName::ValidateWorkflowDraft,
        operations: PAR_WORKFLOWS_03_OPS,
    },
    ParityGroup {
        id: "PAR-WORKFLOWS-04",
        space: Space::Workflows,
        domain: "Workflows",
        shortcut: "5",
        palette_label: "Simuler trajectoire et bornes workflow",
        primary_operation: OperationName::SimulateWorkflow,
        operations: PAR_WORKFLOWS_04_OPS,
    },
    ParityGroup {
        id: "PAR-WORKFLOWS-05",
        space: Space::Workflows,
        domain: "Workflows",
        shortcut: "5",
        palette_label: "Publier workflow, créer ou piloter run",
        primary_operation: OperationName::ListRuns,
        operations: PAR_WORKFLOWS_05_OPS,
    },
    ParityGroup {
        id: "PAR-WORKSPACES-01",
        space: Space::Workspaces,
        domain: "Workspaces",
        shortcut: "2",
        palette_label: "Lister lots, espaces et dépendances",
        primary_operation: OperationName::ListWorkspaces,
        operations: PAR_WORKSPACES_01_OPS,
    },
    ParityGroup {
        id: "PAR-WORKSPACES-02",
        space: Space::Workspaces,
        domain: "Workspaces",
        shortcut: "2",
        palette_label: "Inspecter ou retirer un worktree Git",
        primary_operation: OperationName::ListWorktrees,
        operations: PAR_WORKSPACES_02_OPS,
    },
    ParityGroup {
        id: "PAR-WORKSPACES-03",
        space: Space::Workspaces,
        domain: "Workspaces",
        shortcut: "2",
        palette_label: "Lire diff et snapshots de travail",
        primary_operation: OperationName::GetWorkspaceDiff,
        operations: PAR_WORKSPACES_03_OPS,
    },
    ParityGroup {
        id: "PAR-WORKSPACES-04",
        space: Space::Workspaces,
        domain: "Workspaces",
        shortcut: "2",
        palette_label: "Préparer et publier une intégration",
        primary_operation: OperationName::PrepareIntegration,
        operations: PAR_WORKSPACES_04_OPS,
    },
    ParityGroup {
        id: "PAR-WORKSPACES-05",
        space: Space::Workspaces,
        domain: "Workspaces",
        shortcut: "2",
        palette_label: "Décision réutilisation ou dépendance",
        primary_operation: OperationName::RequestDependency,
        operations: PAR_WORKSPACES_05_OPS,
    },
];

/// Recherche un groupe `PAR-*` par identifiant exact.
#[must_use]
pub fn find_parity_group(id: &str) -> Option<&'static ParityGroup> {
    PARITY_GROUPS.iter().find(|group| group.id == id)
}

/// Retourne les groupes `PAR-*` rattachés à un espace donné.
pub fn parity_groups_for_space(space: Space) -> impl Iterator<Item = &'static ParityGroup> {
    PARITY_GROUPS
        .iter()
        .filter(move |group| group.space == space)
}

/// Vérifie la cohérence interne du registre (10 espaces, 58 groupes, préfixes `op_`).
///
/// # Errors
/// Retourne une description de l'écart si un espace ou un groupe est incohérent.
pub fn validate_registry_consistency() -> Result<(), String> {
    if PARITY_GROUPS.len() != 58 {
        return Err(format!(
            "Attendu 58 groupes PAR, trouvé {}",
            PARITY_GROUPS.len()
        ));
    }
    for desc in TUI_SPACES {
        if parity_groups_for_space(desc.space).next().is_none() {
            return Err(format!("Espace orphelin sans groupe PAR : {}", desc.id));
        }
    }
    for group in PARITY_GROUPS {
        if group.operations.is_empty() {
            return Err(format!("Groupe PAR vide : {}", group.id));
        }
        for op in group.operations {
            if !op.ipc_name.starts_with("op_") {
                return Err(format!(
                    "Nom IPC invalide dans {} : {}",
                    group.id, op.ipc_name
                ));
            }
        }
    }
    Ok(())
}

/// Construit les entrées de la palette de commandes : les 11 raccourcis directs initiaux,
/// les 58 entrées primaires `PAR-*` puis l'ensemble des 200 opérations exposées rattachées
/// à leur espace et groupe de parité.
#[must_use]
pub fn build_palette_entries(fixture: bool) -> Vec<PaletteCommand> {
    let mut entries = quick_palette_entries(fixture);
    let mut seen_group_ops = BTreeSet::new();
    for group in PARITY_GROUPS {
        seen_group_ops.insert(group.primary_operation.as_str());
        entries.push(PaletteCommand {
            operation: group.primary_operation,
            label: group.palette_label,
            space: group.space,
            shortcut: group.shortcut,
            par_group: Some(group.id),
            ipc_name: operation_to_ipc_name(group.primary_operation),
            csv_repair: false,
        });
    }
    for group in PARITY_GROUPS {
        for po in group.operations {
            if seen_group_ops.insert(po.operation.as_str()) {
                entries.push(PaletteCommand {
                    operation: po.operation,
                    label: po.operation.as_str(),
                    space: group.space,
                    shortcut: group.shortcut,
                    par_group: Some(group.id),
                    ipc_name: po.ipc_name,
                    csv_repair: false,
                });
            }
        }
    }
    entries
}

fn quick_palette_entries(fixture: bool) -> Vec<PaletteCommand> {
    let workflow_op = if fixture {
        OperationName::ValidateWorkflowDraft
    } else {
        OperationName::ListProjects
    };
    let workflow_label = if fixture {
        "Valider brouillon workflow/procédure"
    } else {
        "Lister les runs d'un projet"
    };
    vec![
        quick_cmd(
            OperationName::GetOverview,
            "Rafraîchir Overview",
            Space::Overview,
            "1",
        ),
        quick_cmd(
            OperationName::ListGuidedTemplates,
            "Démarrage guidé — lister templates",
            Space::Overview,
            "g",
        ),
        quick_cmd(
            OperationName::ListAgents,
            "Inspecter arbre des agents",
            Space::Agents,
            "3",
        ),
        quick_cmd(
            OperationName::SendHumanMessage,
            "Envoyer un message N+1",
            Space::Conversations,
            "4",
        ),
        quick_cmd(
            OperationName::GetWorkspaceDiff,
            "Ouvrir diff de l'espace de travail",
            Space::Workspaces,
            "2",
        ),
        quick_cmd(workflow_op, workflow_label, Space::Workflows, "5"),
        quick_cmd(
            OperationName::SaveSkillDraft,
            "Sauvegarder brouillon SKILL",
            Space::Skills,
            "6",
        ),
        quick_cmd(
            OperationName::SearchKnowledge,
            "Explorer connaissances et documents",
            Space::Knowledge,
            "7",
        ),
        quick_cmd(
            OperationName::AcquireTerminal,
            "Acquérir contrôle PTY",
            Space::Activity,
            "a",
        ),
        quick_cmd(
            OperationName::ExportReport,
            "Exporter rapport et preuves",
            Space::Reports,
            "9",
        ),
        quick_cmd(
            OperationName::ReadSettings,
            "Ouvrir paramètres locaux et AI-Guard",
            Space::Settings,
            "0",
        ),
    ]
}

const fn quick_cmd(
    operation: OperationName,
    label: &'static str,
    space: Space,
    shortcut: &'static str,
) -> PaletteCommand {
    PaletteCommand {
        operation,
        label,
        space,
        shortcut,
        par_group: None,
        ipc_name: operation_to_ipc_name(operation),
        csv_repair: false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EXCLUDED_INTERNAL_OPERATIONS, operation_to_ipc_name, validate_registry_consistency,
    };
    use unleash_protocol::OperationName;

    #[test]
    fn parity_registry_passes_internal_consistency() {
        validate_registry_consistency().expect("registre PAR cohérent");
        assert_eq!(EXCLUDED_INTERNAL_OPERATIONS.len(), 4);
        for op in OperationName::all_operations() {
            let ipc = operation_to_ipc_name(*op);
            assert!(
                ipc.starts_with("op_") && ipc != "op_unknown",
                "op manquante : {op}"
            );
        }
    }
}
