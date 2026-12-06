// SPDX-License-Identifier: Apache-2.0

import { operationToTauriCommand } from "../ipc/tauriBridge";
import type { OperationKind, OperationName, SpaceId } from "../ipc/types";

export type ParityGroupId =
  | "PAR-OVERVIEW-01"
  | "PAR-OVERVIEW-02"
  | "PAR-OVERVIEW-03"
  | "PAR-OVERVIEW-04"
  | "PAR-OVERVIEW-05"
  | "PAR-ONBOARDING-01"
  | "PAR-AGENTS-01"
  | "PAR-AGENTS-02"
  | "PAR-AGENTS-03"
  | "PAR-AGENTS-04"
  | "PAR-AGENTS-05"
  | "PAR-CONVERSATIONS-01"
  | "PAR-CONVERSATIONS-02"
  | "PAR-CONVERSATIONS-03"
  | "PAR-CONVERSATIONS-04"
  | "PAR-CONVERSATIONS-05"
  | "PAR-WORKSPACES-01"
  | "PAR-WORKSPACES-02"
  | "PAR-WORKSPACES-03"
  | "PAR-WORKSPACES-04"
  | "PAR-WORKSPACES-05"
  | "PAR-WORKFLOWS-01"
  | "PAR-WORKFLOWS-02"
  | "PAR-WORKFLOWS-03"
  | "PAR-WORKFLOWS-04"
  | "PAR-WORKFLOWS-05"
  | "PAR-AUTOMATION-01"
  | "PAR-AUTOMATION-02"
  | "PAR-AUTOMATION-03"
  | "PAR-AUTOMATION-04"
  | "PAR-AUTOMATION-05"
  | "PAR-AUTOMATION-06"
  | "PAR-SKILLS-01"
  | "PAR-SKILLS-02"
  | "PAR-SKILLS-03"
  | "PAR-SKILLS-04"
  | "PAR-SKILLS-05"
  | "PAR-KNOWLEDGE-01"
  | "PAR-KNOWLEDGE-02"
  | "PAR-KNOWLEDGE-03"
  | "PAR-KNOWLEDGE-04"
  | "PAR-KNOWLEDGE-05"
  | "PAR-ACTIVITY-01"
  | "PAR-ACTIVITY-02"
  | "PAR-ACTIVITY-03"
  | "PAR-ACTIVITY-04"
  | "PAR-ACTIVITY-05"
  | "PAR-REPORTS-01"
  | "PAR-REPORTS-02"
  | "PAR-REPORTS-03"
  | "PAR-REPORTS-04"
  | "PAR-REPORTS-05"
  | "PAR-SETTINGS-01"
  | "PAR-SETTINGS-02"
  | "PAR-SETTINGS-03"
  | "PAR-SETTINGS-04"
  | "PAR-SETTINGS-05"
  | "PAR-LOCAL-01";

export type SpaceComponentName =
  | "OverviewSpace"
  | "AgentsSpace"
  | "MissionsSpace"
  | "WorkspacesSpace"
  | "WorkflowsSpace"
  | "AutomationsSpace"
  | "StudioSpace"
  | "KnowledgeSpace"
  | "TerminalsSpace"
  | "ReportsSpace"
  | "ConnectorsSpace"
  | "SettingsSpace";

export type MappedOperation = {
  readonly operation: OperationName;
  readonly kind: OperationKind;
  readonly tauriCommand: string;
};

export type ParityGroupDefinition = {
  readonly id: ParityGroupId;
  readonly spaceId: SpaceId;
  readonly component: SpaceComponentName;
  readonly title: string;
  readonly operations: readonly MappedOperation[];
};

export type SpaceDefinition = {
  readonly id: SpaceId;
  readonly contractId: string;
  readonly label: string;
  readonly groupCountLabel: string;
  readonly description: string;
  readonly shortcut: string;
  readonly primaryComponent: SpaceComponentName;
  readonly parityGroupIds: readonly ParityGroupId[];
};

function mapOps(
  entries: ReadonlyArray<readonly [OperationName, OperationKind]>,
): readonly MappedOperation[] {
  return entries.map(([operation, kind]) => ({
    operation,
    kind,
    tauriCommand: operationToTauriCommand(operation),
  }));
}

export const PARITY_GROUPS: readonly ParityGroupDefinition[] = [
  {
    id: "PAR-OVERVIEW-01",
    spaceId: "overview",
    component: "OverviewSpace",
    title: "Projets, goals, missions, capacité globale et état snapshot",
    operations: mapOps([
      ["CreateProject", "command"],
      ["GetGoal", "query"],
      ["GetMission", "query"],
      ["GetOverview", "query"],
      ["GetProject", "query"],
      ["GetStateSnapshot", "query"],
      ["ListGoals", "query"],
      ["ListMissions", "query"],
      ["ListProjects", "query"],
      ["ReviseProject", "command"],
    ]),
  },
  {
    id: "PAR-OVERVIEW-02",
    spaceId: "overview",
    component: "OverviewSpace",
    title: "Goals, mandat et décision de clôture de goal",
    operations: mapOps([
      ["CreateGoal", "command"],
      ["GetGoal", "query"],
      ["RecordGoalDecision", "command"],
      ["ReviseGoal", "command"],
    ]),
  },
  {
    id: "PAR-OVERVIEW-03",
    spaceId: "overview",
    component: "OverviewSpace",
    title: "Affectation, révision et clôture de mission",
    operations: mapOps([
      ["AssignMission", "command"],
      ["GetMission", "query"],
      ["ListDependencies", "query"],
      ["RecordMissionDecision", "command"],
      ["ReviseMission", "command"],
    ]),
  },
  {
    id: "PAR-OVERVIEW-04",
    spaceId: "overview",
    component: "OverviewSpace",
    title: "Pause, reprise et annulation de mission",
    operations: mapOps([
      ["CancelMission", "command"],
      ["GetCommandReceipt", "query"],
      ["GetOperation", "query"],
      ["PauseMission", "command"],
      ["ResumeMission", "command"],
    ]),
  },
  {
    id: "PAR-OVERVIEW-05",
    spaceId: "overview",
    component: "OverviewSpace",
    title: "Alertes, décisions en attente et opérations en vol",
    operations: mapOps([
      ["GetCommandReceipt", "query"],
      ["GetDecision", "query"],
      ["GetOperation", "query"],
      ["ListAlerts", "query"],
      ["ListDecisions", "query"],
    ]),
  },
  {
    id: "PAR-ONBOARDING-01",
    spaceId: "overview",
    component: "AutomationsSpace",
    title: "Démarrage guidé Q-20 et préparation sans StartRun implicite",
    operations: mapOps([
      ["ApplyGuidedSetup", "command"],
      ["CreateGuidedSetupDraft", "command"],
      ["GetGuidedSetupDraft", "query"],
      ["GetGuidedSetupValidation", "query"],
      ["GetOverview", "query"],
      ["GetSetupPreview", "query"],
      ["ListGuidedTemplates", "query"],
      ["SaveGuidedSetupDraft", "command"],
      ["ValidateGuidedSetup", "command"],
    ]),
  },
  {
    id: "PAR-AGENTS-01",
    spaceId: "agents",
    component: "AgentsSpace",
    title: "Hiérarchie N+2/N+1/N, rôles, skills et création d'agent",
    operations: mapOps([
      ["CreateAgent", "command"],
      ["GetAgent", "query"],
      ["GetRoleVersion", "query"],
      ["GetSkillVersion", "query"],
      ["ListAgents", "query"],
    ]),
  },
  {
    id: "PAR-AGENTS-02",
    spaceId: "agents",
    component: "AgentsSpace",
    title: "Invocations, tentatives, dormance, file et affectation",
    operations: mapOps([
      ["AssignTask", "command"],
      ["GetAgent", "query"],
      ["GetInvocation", "query"],
      ["ListInvocations", "query"],
    ]),
  },
  {
    id: "PAR-AGENTS-03",
    spaceId: "agents",
    component: "AgentsSpace",
    title: "Lignée, contexte transmis, compactions et export",
    operations: mapOps([
      ["CompareContexts", "query"],
      ["ExportBundle", "command"],
      ["GetContextManifest", "query"],
      ["GetInvocationManifest", "query"],
      ["RequestContextCompaction", "command"],
    ]),
  },
  {
    id: "PAR-AGENTS-04",
    spaceId: "agents",
    component: "AgentsSpace",
    title: "Fil de conversation et visibilité N+2 distincte",
    operations: mapOps([
      ["GetConversation", "query"],
      ["GetMessage", "query"],
      ["SendHumanMessage", "command"],
    ]),
  },
  {
    id: "PAR-AGENTS-05",
    spaceId: "agents",
    component: "AgentsSpace",
    title: "Pause, reprise, réaffectation, interruption et processus",
    operations: mapOps([
      ["GetProcess", "query"],
      ["PauseMission", "command"],
      ["RequestAgentReassignment", "command"],
      ["RequestInterruption", "command"],
      ["ResumeMission", "command"],
    ]),
  },
  {
    id: "PAR-CONVERSATIONS-01",
    spaceId: "conversations",
    component: "MissionsSpace",
    title: "Liste, lecture et recherche des conversations structurées",
    operations: mapOps([
      ["GetConversation", "query"],
      ["ListConversations", "query"],
      ["SearchConversations", "query"],
    ]),
  },
  {
    id: "PAR-CONVERSATIONS-02",
    spaceId: "conversations",
    component: "MissionsSpace",
    title: "Composition multiligne N+1/N+2 et visibilité",
    operations: mapOps([
      ["GetMessage", "query"],
      ["SendHumanMessage", "command"],
    ]),
  },
  {
    id: "PAR-CONVERSATIONS-03",
    spaceId: "conversations",
    component: "MissionsSpace",
    title: "Citations document, snapshot, preuve, rapport ou décision",
    operations: mapOps([
      ["GetDecision", "query"],
      ["GetReportSnapshot", "query"],
      ["GetResource", "query"],
      ["GetSnapshot", "query"],
      ["ReadEvidence", "query"],
      ["SendHumanMessage", "command"],
    ]),
  },
  {
    id: "PAR-CONVERSATIONS-04",
    spaceId: "conversations",
    component: "MissionsSpace",
    title: "Révisions de mission et décisions approuvées explicitement",
    operations: mapOps([
      ["GetDecision", "query"],
      ["ListDecisions", "query"],
      ["RecordGoalDecision", "command"],
      ["RecordMissionDecision", "command"],
      ["ReviseMission", "command"],
    ]),
  },
  {
    id: "PAR-CONVERSATIONS-05",
    spaceId: "conversations",
    component: "MissionsSpace",
    title: "Brouillon local, reçu après coupure et reprise idempotente",
    operations: mapOps([
      ["GetCommandReceipt", "query"],
      ["GetMessage", "query"],
      ["SendHumanMessage", "command"],
    ]),
  },
  {
    id: "PAR-WORKSPACES-01",
    spaceId: "workspaces",
    component: "WorkspacesSpace",
    title: "Lots, espaces de travail, dépendances et responsables",
    operations: mapOps([
      ["GetDependency", "query"],
      ["GetWorkspace", "query"],
      ["ListDependencies", "query"],
      ["ListWorkspaces", "query"],
    ]),
  },
  {
    id: "PAR-WORKSPACES-02",
    spaceId: "workspaces",
    component: "WorkspacesSpace",
    title: "Branches, worktrees, snapshots et retrait autorisé",
    operations: mapOps([
      ["GetSnapshot", "query"],
      ["GetWorkspace", "query"],
      ["GetWorktree", "query"],
      ["ListWorktrees", "query"],
      ["RetireWorktree", "command"],
    ]),
  },
  {
    id: "PAR-WORKSPACES-03",
    spaceId: "workspaces",
    component: "WorkspacesSpace",
    title: "Diff intégral et comparaison de snapshots",
    operations: mapOps([
      ["GetSnapshot", "query"],
      ["GetWorkspaceDiff", "query"],
    ]),
  },
  {
    id: "PAR-WORKSPACES-04",
    spaceId: "workspaces",
    component: "WorkspacesSpace",
    title: "Préparation et publication d'intégration (blocked_target_checkout)",
    operations: mapOps([
      ["GetIntegration", "query"],
      ["PrepareIntegration", "command"],
      ["PublishIntegration", "command"],
    ]),
  },
  {
    id: "PAR-WORKSPACES-05",
    spaceId: "workspaces",
    component: "WorkspacesSpace",
    title: "Coordination des dépendances et décisions discovery",
    operations: mapOps([
      ["DiscoverResources", "command"],
      ["GetDependency", "query"],
      ["RecordDiscoveryDecision", "command"],
      ["RequestDependency", "command"],
    ]),
  },
  {
    id: "PAR-WORKFLOWS-01",
    spaceId: "workflows",
    component: "WorkflowsSpace",
    title: "Catalogue workflow, versions, usages et diffs",
    operations: mapOps([
      ["GetVersionDiff", "query"],
      ["GetWorkflowVersion", "query"],
      ["ListVersionUsages", "query"],
      ["ListWorkflows", "query"],
    ]),
  },
  {
    id: "PAR-WORKFLOWS-02",
    spaceId: "workflows",
    component: "WorkflowsSpace",
    title: "Création et édition de brouillons workflow",
    operations: mapOps([
      ["CreateWorkflowDraft", "command"],
      ["DraftWorkflowFromIntent", "command"],
      ["GetWorkflowDraft", "query"],
      ["ReadArtifact", "query"],
      ["SaveWorkflowDraft", "command"],
    ]),
  },
  {
    id: "PAR-WORKFLOWS-03",
    spaceId: "workflows",
    component: "WorkflowsSpace",
    title: "Normalisation, validation et diagnostics du workflow",
    operations: mapOps([
      ["GetWorkflowValidation", "query"],
      ["NormalizeWorkflowDraft", "command"],
      ["ValidateWorkflowDraft", "command"],
    ]),
  },
  {
    id: "PAR-WORKFLOWS-04",
    spaceId: "workflows",
    component: "WorkflowsSpace",
    title: "Simulation déterministe et lecture de trajectoire",
    operations: mapOps([
      ["GetWorkflowSimulation", "query"],
      ["SimulateWorkflow", "command"],
    ]),
  },
  {
    id: "PAR-WORKFLOWS-05",
    spaceId: "workflows",
    component: "WorkflowsSpace",
    title: "Publication et cycle de vie des Runs",
    operations: mapOps([
      ["AcceptStep", "command"],
      ["BindRole", "command"],
      ["CancelRun", "command"],
      ["CreateRun", "command"],
      ["GetBinding", "query"],
      ["GetRun", "query"],
      ["ListRuns", "query"],
      ["PauseRun", "command"],
      ["PublishWorkflowVersion", "command"],
      ["RequestCorrection", "command"],
      ["ResumeRun", "command"],
      ["StartRun", "command"],
    ]),
  },
  {
    id: "PAR-AUTOMATION-01",
    spaceId: "workflows",
    component: "AutomationsSpace",
    title: "Catalogue des procédures réutilisables F019 et usages",
    operations: mapOps([
      ["GetAutomationVersion", "query"],
      ["GetVersionDiff", "query"],
      ["ListVersionUsages", "query"],
      ["SearchAutomations", "query"],
    ]),
  },
  {
    id: "PAR-AUTOMATION-02",
    spaceId: "workflows",
    component: "AutomationsSpace",
    title: "Brouillons et apprentissage borné d'automatisation",
    operations: mapOps([
      ["CreateAutomationDraft", "command"],
      ["GetAutomationDraft", "query"],
      ["LearnAutomation", "command"],
      ["SaveAutomationDraft", "command"],
    ]),
  },
  {
    id: "PAR-AUTOMATION-03",
    spaceId: "workflows",
    component: "AutomationsSpace",
    title: "Import CSV, mapping et validation des révisions de données",
    operations: mapOps([
      ["GetAutomationDataRevision", "query"],
      ["ImportAutomationData", "command"],
      ["ValidateAutomationData", "command"],
    ]),
  },
  {
    id: "PAR-AUTOMATION-04",
    spaceId: "workflows",
    component: "AutomationsSpace",
    title: "Validation, évaluation dry-run/live, publication et révocation",
    operations: mapOps([
      ["DeprecateAutomationVersion", "command"],
      ["EvaluateAutomationDraft", "command"],
      ["GetAutomationEvaluation", "query"],
      ["PublishAutomationVersion", "command"],
      ["RevokeAutomationVersion", "command"],
      ["ValidateAutomationDraft", "command"],
    ]),
  },
  {
    id: "PAR-SKILLS-01",
    spaceId: "skills",
    component: "StudioSpace",
    title: "Recherche et inspection des skills, rôles et usages",
    operations: mapOps([
      ["GetRoleVersion", "query"],
      ["GetSkillVersion", "query"],
      ["ListVersionUsages", "query"],
      ["SearchRoles", "query"],
      ["SearchSkills", "query"],
    ]),
  },
  {
    id: "PAR-SKILLS-02",
    spaceId: "skills",
    component: "StudioSpace",
    title: "Découverte préalable et édition de brouillons Skill",
    operations: mapOps([
      ["AttachDiscoveryReceipt", "command"],
      ["CreateSkillDraft", "command"],
      ["DiscoverResources", "command"],
      ["GetSkillDraft", "query"],
      ["RecordDiscoveryDecision", "command"],
      ["SaveSkillDraft", "command"],
    ]),
  },
  {
    id: "PAR-SKILLS-03",
    spaceId: "skills",
    component: "StudioSpace",
    title: "Création et composition de brouillons Rôle",
    operations: mapOps([
      ["CreateRoleDraft", "command"],
      ["GetRoleDraft", "query"],
      ["SaveRoleDraft", "command"],
    ]),
  },
  {
    id: "PAR-SKILLS-04",
    spaceId: "skills",
    component: "StudioSpace",
    title: "Validation de contrats, évaluation et comparaison de versions",
    operations: mapOps([
      ["GetEvaluationReport", "query"],
      ["GetVersionDiff", "query"],
      ["RequestSkillEvaluation", "command"],
      ["ValidateRole", "command"],
      ["ValidateSkill", "command"],
    ]),
  },
  {
    id: "PAR-SKILLS-05",
    spaceId: "skills",
    component: "StudioSpace",
    title: "Publication, dépréciation, révocation et export",
    operations: mapOps([
      ["DeprecateRoleVersion", "command"],
      ["DeprecateSkillVersion", "command"],
      ["ExportBundle", "command"],
      ["ListVersionUsages", "query"],
      ["PublishRoleVersion", "command"],
      ["PublishSkillVersion", "command"],
      ["RevokeRoleVersion", "command"],
      ["RevokeSkillVersion", "command"],
    ]),
  },
  {
    id: "PAR-KNOWLEDGE-01",
    spaceId: "knowledge",
    component: "KnowledgeSpace",
    title: "Recherche connaissance, fraîcheur et découverte",
    operations: mapOps([
      ["DiscoverResources", "command"],
      ["SearchKnowledge", "query"],
    ]),
  },
  {
    id: "PAR-KNOWLEDGE-02",
    spaceId: "knowledge",
    component: "KnowledgeSpace",
    title: "Symboles, dépendances, snapshots et déclaration d'intention",
    operations: mapOps([
      ["DeclareWorkIntent", "command"],
      ["GetDependency", "query"],
      ["GetSnapshot", "query"],
      ["ListDependencies", "query"],
      ["SearchKnowledge", "query"],
    ]),
  },
  {
    id: "PAR-KNOWLEDGE-03",
    spaceId: "knowledge",
    component: "KnowledgeSpace",
    title: "Exploration, prévisualisation et lecture des documents connectés",
    operations: mapOps([
      ["BrowseResources", "query"],
      ["GetResource", "query"],
      ["PreviewResource", "query"],
      ["ReadArtifact", "query"],
      ["SearchResources", "query"],
    ]),
  },
  {
    id: "PAR-KNOWLEDGE-04",
    spaceId: "knowledge",
    component: "KnowledgeSpace",
    title: "Pin, portée documentaire, veille (watch) et rafraîchissement delta",
    operations: mapOps([
      ["AssignDocumentScope", "command"],
      ["AssignResource", "command"],
      ["ConfigureWatch", "command"],
      ["ListAssignments", "query"],
      ["RefreshResource", "command"],
      ["RemoveAssignment", "command"],
    ]),
  },
  {
    id: "PAR-KNOWLEDGE-05",
    spaceId: "knowledge",
    component: "KnowledgeSpace",
    title: "Reçus DiscoveryReceipt, provenance et comparaison de contextes",
    operations: mapOps([
      ["AttachDiscoveryReceipt", "command"],
      ["CompareContexts", "query"],
      ["GetContextManifest", "query"],
      ["GetDiscoveryReceipt", "query"],
      ["ReadArtifact", "query"],
      ["RecordDiscoveryDecision", "command"],
      ["RequestDependency", "command"],
    ]),
  },
  {
    id: "PAR-ACTIVITY-01",
    spaceId: "activity",
    component: "TerminalsSpace",
    title: "Timeline filtrée et instantané d'activité",
    operations: mapOps([
      ["GetActivitySnapshot", "query"],
      ["SearchEvents", "query"],
    ]),
  },
  {
    id: "PAR-ACTIVITY-02",
    spaceId: "activity",
    component: "TerminalsSpace",
    title: "Abonnement flux curseur, rattrapage et inspection de reçus",
    operations: mapOps([
      ["GetCommandReceipt", "query"],
      ["GetOperation", "query"],
      ["GetStateSnapshot", "query"],
      ["SubscribeEvents", "stream"],
    ]),
  },
  {
    id: "PAR-ACTIVITY-03",
    spaceId: "activity",
    component: "TerminalsSpace",
    title: "Inventaire des processus gérés, logs paginés et export",
    operations: mapOps([
      ["DiscoverTerminals", "query"],
      ["ExportBundle", "command"],
      ["GetProcess", "query"],
      ["ListProcesses", "query"],
      ["ReadTerminalLog", "query"],
    ]),
  },
  {
    id: "PAR-ACTIVITY-04",
    spaceId: "activity",
    component: "TerminalsSpace",
    title: "Contrôle PTY sous lease/fence et réconciliation de processus",
    operations: mapOps([
      ["AcquireTerminal", "command"],
      ["ReadTerminalLog", "query"],
      ["ReconcileProcess", "command"],
      ["ReleaseTerminal", "command"],
      ["ResizeTerminal", "command"],
      ["SendTerminalInput", "command"],
      ["StopProcess", "command"],
    ]),
  },
  {
    id: "PAR-ACTIVITY-05",
    spaceId: "activity",
    component: "TerminalsSpace",
    title: "Inspection croisée Git, audit, preuves et ressources",
    operations: mapOps([
      ["GetIntegration", "query"],
      ["GetProcess", "query"],
      ["GetResource", "query"],
      ["GetSnapshot", "query"],
      ["ReadEvidence", "query"],
      ["SearchEvents", "query"],
    ]),
  },
  {
    id: "PAR-AUTOMATION-05",
    spaceId: "activity",
    component: "TerminalsSpace",
    title: "Exécution Run automation, supervision par blocs et réconciliation",
    operations: mapOps([
      ["CancelRun", "command"],
      ["CreateRun", "command"],
      ["GetAutomationDataRevision", "query"],
      ["GetRun", "query"],
      ["PauseRun", "command"],
      ["ReconcileAction", "command"],
      ["ResolveActionOutcome", "command"],
      ["ResumeRun", "command"],
      ["StartRun", "command"],
    ]),
  },
  {
    id: "PAR-REPORTS-01",
    spaceId: "reports",
    component: "ReportsSpace",
    title: "Catalogue des rapports N, N+1, N+2 liés aux goals et missions",
    operations: mapOps([
      ["GetGoal", "query"],
      ["GetMission", "query"],
      ["GetReportSnapshot", "query"],
      ["ListReports", "query"],
    ]),
  },
  {
    id: "PAR-REPORTS-02",
    spaceId: "reports",
    component: "ReportsSpace",
    title: "Lecture intégrale, périmètre, incidents et décisions",
    operations: mapOps([
      ["GetDecision", "query"],
      ["GetReportSnapshot", "query"],
    ]),
  },
  {
    id: "PAR-REPORTS-03",
    spaceId: "reports",
    component: "ReportsSpace",
    title: "Comparaison historique des rapports, versions et snapshots",
    operations: mapOps([
      ["CompareReports", "query"],
      ["GetDecision", "query"],
      ["GetSnapshot", "query"],
      ["GetVersionDiff", "query"],
    ]),
  },
  {
    id: "PAR-REPORTS-04",
    spaceId: "reports",
    component: "ReportsSpace",
    title: "Ouverture des preuves sources, artefacts et applicabilité",
    operations: mapOps([
      ["GetResource", "query"],
      ["GetSnapshot", "query"],
      ["ReadArtifact", "query"],
      ["ReadEvidence", "query"],
    ]),
  },
  {
    id: "PAR-REPORTS-05",
    spaceId: "reports",
    component: "ReportsSpace",
    title: "Création de snapshot et export Markdown/JSON/bundle",
    operations: mapOps([
      ["CreateReportSnapshot", "command"],
      ["ExportBundle", "command"],
      ["ExportReport", "command"],
      ["ReadArtifact", "query"],
    ]),
  },
  {
    id: "PAR-AUTOMATION-06",
    spaceId: "reports",
    component: "ReportsSpace",
    title: "Résultats par ligne, dérive et réparation séparée mandatée",
    operations: mapOps([
      ["CreateReportSnapshot", "command"],
      ["CreateRun", "command"],
      ["ExportReport", "command"],
      ["GetAutomationEvaluation", "query"],
      ["GetReportSnapshot", "query"],
      ["GetRun", "query"],
      ["GetVersionDiff", "query"],
      ["ReadArtifact", "query"],
      ["ReadEvidence", "query"],
      ["ReconcileAction", "command"],
      ["RepairAutomation", "command"],
      ["ResolveActionOutcome", "command"],
    ]),
  },
  {
    id: "PAR-SETTINGS-01",
    spaceId: "settings",
    component: "SettingsSpace",
    title: "Profils fournisseurs, références coffre et import natif BeginSecretImport",
    operations: mapOps([
      ["BeginSecretImport", "command"],
      ["GetProviderProfile", "query"],
      ["GetSecretReferenceStatus", "query"],
      ["ListProviderProfiles", "query"],
      ["RevokeSecretReference", "command"],
      ["SetProviderProfile", "command"],
      ["SetSecretReference", "command"],
      ["TestProviderProfile", "command"],
    ]),
  },
  {
    id: "PAR-SETTINGS-02",
    spaceId: "settings",
    component: "ConnectorsSpace",
    title: "Connecteurs documentaires Google Drive / OneDrive / Notion et OAuth PKCE",
    operations: mapOps([
      ["CancelAccountConnection", "command"],
      ["ConnectAccount", "command"],
      ["DisconnectAccount", "command"],
      ["GetAccountConnection", "query"],
      ["GetConnectorAccount", "query"],
      ["ListConnectorAccounts", "query"],
      ["TestConnectorAccount", "command"],
    ]),
  },
  {
    id: "PAR-SETTINGS-03",
    spaceId: "settings",
    component: "SettingsSpace",
    title: "Politiques, AI-Guard, isolation standard/strict, approbations et déclassification",
    operations: mapOps([
      ["ConfigureGuard", "command"],
      ["ReadGuardHealth", "query"],
      ["ReadPolicySummary", "query"],
      ["RecordDeclassificationDecision", "command"],
      ["ResolveActionApproval", "command"],
      ["ResumeSubject", "command"],
      ["RevokeSubject", "command"],
      ["SetPolicy", "command"],
      ["SuspendSubject", "command"],
    ]),
  },
  {
    id: "PAR-SETTINGS-04",
    spaceId: "settings",
    component: "SettingsSpace",
    title: "Pool global 5/50, réserve de contrôle, réglages et capacités client",
    operations: mapOps([
      ["GetClientCapabilities", "query"],
      ["ReadSettings", "query"],
      ["SetProviderProfile", "command"],
      ["SetSettings", "command"],
    ]),
  },
  {
    id: "PAR-SETTINGS-05",
    spaceId: "settings",
    component: "SettingsSpace",
    title: "Rétention, sauvegardes, restauration, réconciliation, santé et arrêt daemon",
    operations: mapOps([
      ["AcquireTerminal", "command"],
      ["GetBackupManifest", "query"],
      ["GetDaemonStatus", "query"],
      ["GetHealth", "query"],
      ["InspectRecovery", "query"],
      ["PurgeHistory", "command"],
      ["ReadSettings", "query"],
      ["RebuildIndex", "command"],
      ["ReconcileAction", "command"],
      ["RequestBackup", "command"],
      ["ResolveActionOutcome", "command"],
      ["RestoreBackup", "command"],
      ["ResumeRecoveredInvocation", "command"],
      ["SetSettings", "command"],
      ["StopDaemon", "command"],
      ["ValidateBackup", "command"],
    ]),
  },
  {
    id: "PAR-LOCAL-01",
    spaceId: "settings",
    component: "SettingsSpace",
    title: "Modèles locaux (Ollama / LM Studio / llama.cpp), localité et probes phasés",
    operations: mapOps([
      ["GetProviderProfile", "query"],
      ["ListProviderProfiles", "query"],
      ["ReadSettings", "query"],
      ["SetProviderProfile", "command"],
      ["TestProviderProfile", "command"],
    ]),
  },
];

export const PARITY_GROUP_REGISTRY: Readonly<Record<ParityGroupId, ParityGroupDefinition>> =
  Object.fromEntries(PARITY_GROUPS.map((group) => [group.id, group])) as Record<
    ParityGroupId,
    ParityGroupDefinition
  >;

export const SPACE_DEFINITIONS: readonly SpaceDefinition[] = [
  {
    id: "overview",
    contractId: "UI-OVERVIEW",
    label: "Vue d'ensemble",
    groupCountLabel: "6 PAR",
    description:
      "État daemon, pool global 5/50, approbations, alertes, démarrage guidé et accès rapide",
    shortcut: "1",
    primaryComponent: "OverviewSpace",
    parityGroupIds: [
      "PAR-OVERVIEW-01",
      "PAR-OVERVIEW-02",
      "PAR-OVERVIEW-03",
      "PAR-OVERVIEW-04",
      "PAR-OVERVIEW-05",
      "PAR-ONBOARDING-01",
    ],
  },
  {
    id: "workspaces",
    contractId: "UI-WORKSPACES",
    label: "Espaces de travail",
    groupCountLabel: "5 PAR",
    description: "Dépôts Git, worktrees, diffs, dépendances et intégrations",
    shortcut: "2",
    primaryComponent: "WorkspacesSpace",
    parityGroupIds: [
      "PAR-WORKSPACES-01",
      "PAR-WORKSPACES-02",
      "PAR-WORKSPACES-03",
      "PAR-WORKSPACES-04",
      "PAR-WORKSPACES-05",
    ],
  },
  {
    id: "agents",
    contractId: "UI-AGENTS",
    label: "Agents",
    groupCountLabel: "5 PAR",
    description: "Arbre hiérarchique N+2/N+1/N, file d'invocations, contexte transmis et contrôles",
    shortcut: "3",
    primaryComponent: "AgentsSpace",
    parityGroupIds: [
      "PAR-AGENTS-01",
      "PAR-AGENTS-02",
      "PAR-AGENTS-03",
      "PAR-AGENTS-04",
      "PAR-AGENTS-05",
    ],
  },
  {
    id: "conversations",
    contractId: "UI-CONVERSATIONS",
    label: "Missions & Échanges",
    groupCountLabel: "5 PAR",
    description:
      "Projets, missions, fils structurés N+2/N+1, citations de preuves et décisions approuvées",
    shortcut: "4",
    primaryComponent: "MissionsSpace",
    parityGroupIds: [
      "PAR-CONVERSATIONS-01",
      "PAR-CONVERSATIONS-02",
      "PAR-CONVERSATIONS-03",
      "PAR-CONVERSATIONS-04",
      "PAR-CONVERSATIONS-05",
    ],
  },
  {
    id: "workflows",
    contractId: "UI-WORKFLOWS",
    label: "Workflows",
    groupCountLabel: "9 PAR",
    description:
      "Exécutions de workflow, brouillons, validation, simulation et procédures réutilisables",
    shortcut: "5",
    primaryComponent: "WorkflowsSpace",
    parityGroupIds: [
      "PAR-WORKFLOWS-01",
      "PAR-WORKFLOWS-02",
      "PAR-WORKFLOWS-03",
      "PAR-WORKFLOWS-04",
      "PAR-WORKFLOWS-05",
      "PAR-AUTOMATION-01",
      "PAR-AUTOMATION-02",
      "PAR-AUTOMATION-03",
      "PAR-AUTOMATION-04",
    ],
  },
  {
    id: "skills",
    contractId: "UI-SKILLS",
    label: "Atelier Compétences",
    groupCountLabel: "5 PAR",
    description:
      "Registre versionné Compétences, Rôles et Contrats : découverte, brouillon, validation, publication",
    shortcut: "6",
    primaryComponent: "StudioSpace",
    parityGroupIds: [
      "PAR-SKILLS-01",
      "PAR-SKILLS-02",
      "PAR-SKILLS-03",
      "PAR-SKILLS-04",
      "PAR-SKILLS-05",
    ],
  },
  {
    id: "knowledge",
    contractId: "UI-KNOWLEDGE",
    label: "Connaissances",
    groupCountLabel: "5 PAR",
    description:
      "Index de connaissance, recherche, réceptions de découverte, provenance et dépôts/documents",
    shortcut: "7",
    primaryComponent: "KnowledgeSpace",
    parityGroupIds: [
      "PAR-KNOWLEDGE-01",
      "PAR-KNOWLEDGE-02",
      "PAR-KNOWLEDGE-03",
      "PAR-KNOWLEDGE-04",
      "PAR-KNOWLEDGE-05",
    ],
  },
  {
    id: "activity",
    contractId: "UI-ACTIVITY",
    label: "Activité",
    groupCountLabel: "6 PAR",
    description:
      "Chronologie, pool de terminaux/processus, journal PTY paginé, sauvegardes et réconciliation d'issue inconnue",
    shortcut: "8",
    primaryComponent: "TerminalsSpace",
    parityGroupIds: [
      "PAR-ACTIVITY-01",
      "PAR-ACTIVITY-02",
      "PAR-ACTIVITY-03",
      "PAR-ACTIVITY-04",
      "PAR-ACTIVITY-05",
      "PAR-AUTOMATION-05",
    ],
  },
  {
    id: "reports",
    contractId: "UI-REPORTS",
    label: "Rapports",
    groupCountLabel: "6 PAR",
    description:
      "Rapports N/N+1/N+2, comparaisons, preuves, exports et réparation d'automatisation",
    shortcut: "9",
    primaryComponent: "ReportsSpace",
    parityGroupIds: [
      "PAR-REPORTS-01",
      "PAR-REPORTS-02",
      "PAR-REPORTS-03",
      "PAR-REPORTS-04",
      "PAR-REPORTS-05",
      "PAR-AUTOMATION-06",
    ],
  },
  {
    id: "settings",
    contractId: "UI-SETTINGS",
    label: "Paramètres",
    groupCountLabel: "6 PAR",
    description:
      "Profils locaux/distants, politiques, AI-Guard, isolation, secrets natifs et connecteurs",
    shortcut: "0",
    primaryComponent: "SettingsSpace",
    parityGroupIds: [
      "PAR-SETTINGS-01",
      "PAR-SETTINGS-02",
      "PAR-SETTINGS-03",
      "PAR-SETTINGS-04",
      "PAR-SETTINGS-05",
      "PAR-LOCAL-01",
    ],
  },
];

export function getSpaceDefinition(spaceId: SpaceId): SpaceDefinition {
  const found = SPACE_DEFINITIONS.find((space) => space.id === spaceId);
  if (found) {
    return found;
  }
  return SPACE_DEFINITIONS[0] as SpaceDefinition;
}

export function getParityGroupsForSpace(spaceId: SpaceId): readonly ParityGroupDefinition[] {
  return PARITY_GROUPS.filter((group) => group.spaceId === spaceId);
}

export function getSpaceOperations(spaceId: SpaceId): readonly MappedOperation[] {
  const seen = new Set<OperationName>();
  const collected: MappedOperation[] = [];
  for (const group of getParityGroupsForSpace(spaceId)) {
    for (const op of group.operations) {
      if (!seen.has(op.operation)) {
        seen.add(op.operation);
        collected.push(op);
      }
    }
  }
  return collected;
}

export function getAllMappedOperations(): readonly OperationName[] {
  const seen = new Set<OperationName>();
  for (const group of PARITY_GROUPS) {
    for (const op of group.operations) {
      seen.add(op.operation);
    }
  }
  return Array.from(seen);
}
