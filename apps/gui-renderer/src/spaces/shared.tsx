// SPDX-License-Identifier: Apache-2.0

import {
  useCallback,
  useContext,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Button } from "react-aria-components";
import { Skeleton } from "../components/Skeleton";
import { StructuredDataView } from "../components/ui/StructuredDetailModal";
import { ProjectContext } from "../ipc/projectContext";
import { PROJECTS_REQUEST } from "../ipc/projections";
import type {
  CommandReceipt,
  EventCursor,
  GuiCommandInput,
  GuiQueryInput,
  GuiStreamNotification,
  OperationName,
  SpaceId,
  StreamSubscription,
  TransportAdapter,
} from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { UUID_PATTERN, newUuid } from "../ipc/uuid";
import { getParityGroupsForSpace, type MappedOperation, type ParityGroupId } from "./registry";

const UUID_REGEX = new RegExp(`^${UUID_PATTERN}$`);

export function isValidUuid(value: string): boolean {
  return UUID_REGEX.test(value.trim());
}

export function asRecord(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("Projection IPC illisible (objet attendu)");
  }
  return value as Record<string, unknown>;
}

export function asOptionalRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  return value as Record<string, unknown>;
}

export function readString(record: Record<string, unknown>, key: string, fallback = ""): string {
  const value = record[key];
  return typeof value === "string" ? value : fallback;
}

export function readOptionalString(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === "string" && value.length > 0 ? value : null;
}

export function readNumber(record: Record<string, unknown>, key: string, fallback = 0): number {
  const value = record[key];
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

export function readOptionalNumber(record: Record<string, unknown>, key: string): number | null {
  const value = record[key];
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

export function decodeRecordList(
  value: unknown,
  candidateKeys: readonly string[] = ["items"],
): Record<string, unknown>[] {
  if (Array.isArray(value)) {
    return value.map((entry) => asRecord(entry));
  }
  const obj = asRecord(value);
  for (const key of candidateKeys) {
    const nested = obj[key];
    if (Array.isArray(nested)) {
      return nested.map((entry) => asRecord(entry));
    }
  }
  throw new Error("Liste IPC illisible");
}

export type ProjectSourceItem = {
  readonly kind: string;
  readonly pathOrUri: string;
  readonly label: string;
  readonly readOnly: boolean;
};

export type ProjectRepoItem = {
  readonly repoId: string;
  readonly rootPath: string;
  readonly defaultBranch: string | null;
};

export type ProjectSummaryItem = {
  readonly id: string;
  readonly name: string;
  readonly description: string;
  readonly weight: number;
  readonly primaryRootPath: string | null;
  readonly sources: readonly ProjectSourceItem[];
  readonly repositories: readonly ProjectRepoItem[];
  readonly revision: number;
};

export function decodeProjectList(value: unknown): ProjectSummaryItem[] {
  return decodeRecordList(value, ["projects", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "project_id");
    if (!id) {
      return [];
    }
    const rawSources = Array.isArray(rec.sources) ? rec.sources : [];
    const sources = rawSources.flatMap((entry) => {
      const s = asOptionalRecord(entry);
      if (!s) {
        return [];
      }
      return [
        {
          kind: readString(s, "kind", "directory"),
          pathOrUri: readString(s, "path_or_uri", ""),
          label: readString(s, "label", ""),
          readOnly: s.read_only === true,
        },
      ];
    });
    const rawRepos = Array.isArray(rec.repositories) ? rec.repositories : [];
    const repositories = rawRepos.flatMap((entry) => {
      const r = asOptionalRecord(entry);
      if (!r) {
        return [];
      }
      const repoId = readOptionalString(r, "repo_id");
      if (!repoId) {
        return [];
      }
      return [
        {
          repoId,
          rootPath: readString(r, "root_path", ""),
          defaultBranch: readOptionalString(r, "default_branch"),
        },
      ];
    });
    return [
      {
        id,
        name: readString(rec, "name", id),
        description: readString(rec, "description", ""),
        weight: readNumber(rec, "weight", 1),
        primaryRootPath: readOptionalString(rec, "primary_root_path"),
        sources,
        repositories,
        revision: readNumber(rec, "revision", 1),
      },
    ];
  });
}

export type SecretRefRow = {
  readonly refId: string;
  readonly aggregateId: string | null;
  readonly namespace: string;
  readonly purpose: string;
  readonly targetKind: string;
  readonly targetId: string | null;
  readonly scopeKind: string | null;
  readonly scopeId: string | null;
  readonly status: string;
  readonly revision: number;
};

export function decodeSecretRefs(value: unknown): SecretRefRow[] {
  const states = new Set(["pending_import", "active", "locked", "revoked_local", "revoked_remote"]);
  return decodeRecordList(value, ["references", "items"]).flatMap((rec) => {
    const refId = readOptionalString(rec, "secret_ref_id") ?? readOptionalString(rec, "ref_id");
    const status = readOptionalString(rec, "status");
    if (!refId?.trim() || !status || !states.has(status)) return [];

    const revision = readOptionalNumber(rec, "revision");
    const hasRevision = revision !== null && Number.isSafeInteger(revision) && revision >= 0;
    const aggregateId =
      hasRevision && UUID_REGEX.test(refId) && refId !== "00000000-0000-0000-0000-000000000000"
        ? refId
        : null;
    return [
      {
        refId,
        aggregateId,
        namespace: readString(rec, "namespace", "default"),
        purpose: readString(rec, "purpose"),
        targetKind: readString(rec, "target_kind"),
        targetId: readOptionalString(rec, "target_id"),
        scopeKind: readOptionalString(rec, "scope_kind"),
        scopeId: readOptionalString(rec, "scope_id"),
        status,
        revision: hasRevision ? revision : 0,
      },
    ];
  });
}

export function useProjectDirectory(
  transport: TransportAdapter,
  preferredProjectId: string | null | undefined,
  attempt: number,
  enabled = true,
) {
  const global = useContext(ProjectContext);
  const projectsRead = useIpcRead(
    transport,
    "ListProjects",
    enabled ? PROJECTS_REQUEST : null,
    decodeProjectList,
    attempt,
  );
  const [selectedOverride, setSelectedOverride] = useState<string | null>(null);

  const projects = useMemo(
    () => (projectsRead.state === "ready" ? projectsRead.data : (projectsRead.previousData ?? [])),
    [projectsRead],
  );

  const selectedProjectId = useMemo(() => {
    if (global && global.projectId !== null) {
      return global.projectId;
    }
    if (selectedOverride && projects.some((p) => p.id === selectedOverride)) {
      return selectedOverride;
    }
    if (preferredProjectId) {
      return preferredProjectId;
    }
    return projects[0]?.id ?? null;
  }, [global, preferredProjectId, projects, selectedOverride]);

  const selectedProject = useMemo(
    () => projects.find((p) => p.id === selectedProjectId) ?? null,
    [projects, selectedProjectId],
  );

  return {
    projectsRead,
    projects,
    selectedProjectId,
    selectedProject,
    isGlobal: global !== null,
    selectedWorkspaceId: global?.workspace?.id ?? null,
    selectedWorkspaceRepoId: global?.workspace?.repoId ?? null,
    selectedWorktreeId: global?.workspace?.worktreeId ?? null,
    setSelectedProjectId: global?.setProjectId ?? setSelectedOverride,
  };
}

export type SpaceCommandState =
  | { kind: "idle" }
  | { kind: "submitting"; operation: OperationName; commandId: string }
  | {
      kind: "receipt";
      operation: OperationName;
      receipt: CommandReceipt;
      command: GuiCommandInput;
    }
  | {
      kind: "outcome_unknown";
      operation: OperationName;
      command: GuiCommandInput;
      reason: string;
      inspectedReceipt: unknown;
    }
  | {
      kind: "retryable";
      operation: OperationName;
      command: GuiCommandInput;
      message: string;
    }
  | {
      kind: "stale_lineage";
      operation: OperationName;
      command: GuiCommandInput;
      message: string;
    }
  | {
      kind: "refused";
      operation: OperationName;
      command: GuiCommandInput;
      code: string;
      reasonCode: string | null;
      message: string;
    };

export function sanitizeDaemonErrorText(raw: string): string {
  // Retirer les fragments Debug Rust de type `Variant { field: value }` (`A04-012`).
  const strippedDebug = raw.replace(/\s*\{[A-Za-z0-9_]+:\s*(?:true|false|\d+|"[^"]*")[^}]*\}/g, "");
  return strippedDebug.replace(/\s{2,}/g, " ").trim();
}

export function formatReceiptStateLabel(state: CommandReceipt["state"]): string {
  switch (state) {
    case "completed":
      return "Action terminée";
    case "accepted":
      return "Action acceptée";
    case "blocked":
      return "Action bloquée";
    case "rejected":
      return "Action refusée";
  }
}

export function formatEnumLabel(value: string): string {
  const labels: Record<string, string> = {
    broker_only: "Courtier seul (sans Guard externe)",
    guard_optional: "AI-Guard facultatif",
    guard_required: "AI-Guard obligatoire",
    none_accepted: "Aucun profil externe",
    "unleash.guard_mapping.approval_v1": "Approbation v1 (Guard)",
    observed_success: "Succès observé",
    observed_failure: "Échec observé",
    outcome_unknown: "Issue inconnue",
    approval_required: "Approbation humaine requise",
    observe_then_decide: "Observation avant décision",
    confirmed_failure_no_effect: "Échec confirmé sans effet externe",
    still_running: "Toujours en cours côté cible",
    conflict: "Conflit détecté côté cible",
    unknown: "Toujours incertain",
    confirmed_success: "Succès confirmé par preuve",
    abandon_effect: "Abandonner l'effet incertain",
    accept_risk_retry: "Autoriser une nouvelle action liée",
    external_effect: "Effet externe",
    model_dispatch: "Appel modèle",
    external_effect_confirmed_by_evidence: "Effet externe confirmé hors bande",
    forbidden: "Sans modèle (replay déterministe)",
    allowed_bounded: "Modèle borné autorisé",
    replay: "Replay sans modèle",
    supervised: "Supervision par blocs",
    ready: "Prêt",
    read_only_recovery: "Reprise en lecture seule",
    starting: "Démarrage",
    stopping: "Arrêt en cours",
    active: "Actif",
    dormant: "Dormant",
    eligible: "Éligible",
    blocked: "Bloqué",
    paused: "En pause",
    queued: "En file",
    waiting_tool: "Attente outil",
    error: "Erreur",
    retired: "Retiré",
    running: "En cours",
    waiting: "En attente",
    idle: "Inactif",
    none: "Aucune",
    validated: "Validée",
    complete: "Complète",
    incomplete: "Incomplète",
    invalid: "Invalide",
    handed_over: "Restauration remise (bascule manuelle requise)",
    human: "Validation humaine",
    owner_agent: "Agent propriétaire",
    mechanical: "Clôture mécanique",
    mechanical_gate: "Clôture mécanique",
    user: "Utilisateur",
    agent: "Agent",
    draining: "Transition en cours (draining)",
    stopped: "Arrêté",
    degraded: "Dégradé",
    requested: "Demandée",
    neutralizing: "Neutralisation en cours",
    capsule_ready: "Capsule prête",
    aborted: "Annulée",
    claimed: "Prise en charge",
    dispatching: "En cours de distribution",
    not_dispatched: "En attente d'envoi",
    completed: "Terminée",
    succeeded: "Réussie",
    failed: "Échouée",
    cancelled: "Annulée",
    authorized: "Autorisée",
    healthy: "Opérationnel",
    unhealthy: "Indisponible",
    unavailable: "Indisponible",
    unknown_after_send: "Issue inconnue après envoi",
    in_flight: "En cours d'exécution",
    awaiting_human: "En attente d'intervention",
    awaiting_approval: "Validation humaine requise",
    cancel_requested: "Annulation demandée",
    external_write: "Écriture externe",
    local_write: "Écriture locale",
    local_read: "Lecture locale",
    process_exec: "Exécution de processus",
    network_egress: "Sortie réseau",
    pending: "En attente",
    satisfied: "Satisfaite",
    unsatisfied: "Non satisfaite",
    open: "Ouvert",
    closed: "Fermé",
    reconciled: "Réconciliée",
    abandoned: "Abandonnée",
    disposed: "Traitée",
    current: "Courante",
    stale: "Obsolète",
    diverged: "Divergente",
    restored: "Restaurée",
    public: "Publique",
    project: "Projet",
    confidential: "Confidentielle",
    restricted: "Restreinte",
    ProjectCreated: "Projet créé",
    ProjectRevised: "Projet mis à jour",
    WorkflowDraftCreated: "Brouillon de workflow créé",
    WorkflowDraftValidated: "Brouillon de workflow validé",
    WorkflowVersionPublished: "Version du workflow publiée",
    RunCreated: "Exécution préparée",
    RunStarted: "Exécution démarrée",
    RunPaused: "Exécution mise en pause",
    RunResumed: "Exécution reprise",
    RunCompleted: "Exécution terminée",
    RunFailed: "Exécution échouée",
    RunCancelled: "Exécution annulée",
    RunBlocked: "Exécution bloquée",
    MissionCreated: "Mission créée",
    MissionAssigned: "Mission attribuée",
    MissionCompleted: "Mission terminée",
    MissionPaused: "Mission mise en pause",
    MissionResumed: "Mission reprise",
    MissionCancelled: "Mission annulée",
    AgentCreated: "Agent créé",
    ActionIntentRecorded: "Intention d’action enregistrée",
    ActionAuthorized: "Action autorisée",
    ActionBlocked: "Action bloquée",
    ActionObservedSuccess: "Succès d’action observé",
    ActionOutcomeUnknown: "Issue d’action inconnue",
    ActionReconciled: "Action réconciliée",
    ApprovalRequested: "Approbation demandée",
    DecisionRecorded: "Décision enregistrée",
    ProviderProfileConfigured: "Profil modèle configuré",
    BackupRequested: "Sauvegarde demandée",
    GoalCreated: "Objectif créé",
    HumanMessageSent: "Message envoyé",
    SubjectSuspended: "Accès suspendu",
    SubjectResumed: "Accès rétabli",
    SubjectRevoked: "Accès révoqué",
    BundleExported: "Paquet exporté",
    GuidedSetupDraftCreated: "Préparation créée",
    GuidedSetupDraftApplied: "Préparation appliquée",
  };
  return labels[value] ?? value.replace(/_/g, " ");
}

export function formatApprovalReason(reason: string, commandSummary?: string | null): string {
  const trimmed = reason.trim();
  if (!trimmed || trimmed === "approval_required" || trimmed === "state:approval_required") {
    return commandSummary
      ? `Validation humaine requise · ${commandSummary}`
      : "Validation humaine requise";
  }
  if (trimmed.startsWith("state:")) {
    const code = trimmed.slice("state:".length).trim();
    return formatEnumLabel(code);
  }
  if (/^[a-z][a-z0-9_]*$/u.test(trimmed)) {
    const translated = formatEnumLabel(trimmed);
    if (translated !== trimmed.replace(/_/g, " ")) {
      return translated;
    }
  }
  return trimmed;
}

export function formatApprovalScope(
  scope: string | null | undefined,
  projectName?: string | null,
): string {
  const trimmed = scope?.trim() ?? "";
  if (!trimmed || trimmed === "global") {
    return projectName ? `${projectName} · périmètre vérifié` : "Portée globale vérifiée";
  }
  if (isValidUuid(trimmed) || /^[a-f0-9-]{24,}$/iu.test(trimmed)) {
    return projectName
      ? `${projectName} · opération protégée`
      : "Opération protégée (périmètre vérifié)";
  }
  if (trimmed === "external_effect") {
    return "Effet externe contrôlé";
  }
  if (trimmed === "backup" || trimmed === "backup_request") {
    return "Sauvegarde locale protégée";
  }
  return formatEnumLabel(trimmed);
}

export function extractErrorDetails(error: unknown): {
  code: string | null;
  reasonCode: string | null;
  retryClass: string | null;
  message: string;
} {
  if (error instanceof Error) {
    const extra = error as unknown as Record<string, unknown>;
    return {
      code: typeof extra.code === "string" ? extra.code : null,
      reasonCode: typeof extra.reason_code === "string" ? extra.reason_code : null,
      retryClass: typeof extra.retry_class === "string" ? extra.retry_class : null,
      message: sanitizeDaemonErrorText(error.message),
    };
  }
  const obj = asOptionalRecord(error);
  if (obj) {
    return {
      code: typeof obj.code === "string" ? obj.code : null,
      reasonCode: typeof obj.reason_code === "string" ? obj.reason_code : null,
      retryClass: typeof obj.retry_class === "string" ? obj.retry_class : null,
      message:
        typeof obj.message === "string"
          ? sanitizeDaemonErrorText(obj.message)
          : "Erreur de communication locale",
    };
  }
  return {
    code: null,
    reasonCode: null,
    retryClass: null,
    message:
      typeof error === "string"
        ? sanitizeDaemonErrorText(error)
        : "Erreur de communication locale inconnue",
  };
}

export function isOutcomeUnknownError(details: {
  code: string | null;
  reasonCode: string | null;
  retryClass: string | null;
  message: string;
}): boolean {
  if (
    details.code === "OutcomeUnknown" ||
    details.retryClass === "after_reconciliation" ||
    details.code === null
  ) {
    return true;
  }
  return (
    details.code === "InternalFailure" &&
    /(?:connexion ipc|délai dépassé|timeout|interrompu|socket|issue inconnue|econnrefused|epipe|broken pipe)/i.test(
      details.message,
    )
  );
}

export function isSuccessReceiptState(state: CommandReceipt["state"]): boolean {
  return state === "accepted" || state === "completed";
}

export type RunControlFeedbackState =
  | { readonly kind: "pending"; readonly message: string; readonly details?: string }
  | { readonly kind: "success"; readonly message: string; readonly details?: string }
  | { readonly kind: "error"; readonly message: string; readonly details?: string }
  | {
      readonly kind: "outcome_unknown";
      readonly operation: "PauseRun" | "ResumeRun" | "CancelRun" | "StartRun";
      readonly commandId: string;
      readonly projectId: string | null;
      readonly expectedRevision: number;
      readonly reason: string;
      readonly inspectedReceipt: unknown;
    };

export async function executeRunControlWithRetry(
  transport: TransportAdapter,
  options: {
    op: "PauseRun" | "ResumeRun" | "CancelRun";
    projectId: string | null;
    runId: string;
    initialRevision: number;
    reason: string;
    setFeedback: (
      next:
        | RunControlFeedbackState
        | ((prev: RunControlFeedbackState | null) => RunControlFeedbackState | null),
    ) => void;
    onSuccess: () => void;
  },
): Promise<void> {
  const { op, projectId, runId, initialRevision, reason, setFeedback, onSuccess } = options;
  const requestLabel = {
    PauseRun: "Demande de pause",
    ResumeRun: "Demande de reprise",
    CancelRun: "Demande d’annulation",
  }[op];
  setFeedback({
    kind: "pending",
    message: `${requestLabel} en cours…`,
    details: `${op} · run=${runId}`,
  });
  let nextRev = initialRevision;
  for (let attemptIdx = 0; attemptIdx < 12; attemptIdx += 1) {
    let getRunTransportFailed = false;
    try {
      const runSnap = await transport.executeQuery("GetRun", {
        project_id: projectId,
        payload: { run_id: runId },
      });
      const snapRec = asRecord(runSnap.result);
      const latestRev = readOptionalNumber(snapRec, "revision");
      if (latestRev !== null && latestRev > 0) {
        nextRev = latestRev;
      }
    } catch (snapErr) {
      // AUD-P5-UNLEASH-015 : si la lecture d'état échoue sur perte de service, le signaler
      // dès le premier essai au lieu de l'avaler silencieusement.
      const snapDetails = extractErrorDetails(snapErr);
      if (snapDetails.code === "ServiceUnavailable" || snapDetails.code === "DaemonUnavailable") {
        getRunTransportFailed = true;
      }
    }
    if (getRunTransportFailed && attemptIdx > 0) {
      setFeedback({
        kind: "error",
        message: `${requestLabel} impossible : service temporairement injoignable lors de la vérification d’état.`,
        details: `${op} · run=${runId}`,
      });
      return;
    }

    const attemptCommandId = newUuid();
    try {
      const receipt = await transport.submitCommand(op, {
        project_id: projectId,
        aggregate_id: runId,
        expected_revision: nextRev,
        command_id: attemptCommandId,
        payload: { reason },
      });
      const receiptDetails = `${op} · run=${runId} · état du reçu=${receipt.state} · révision du reçu=${String(receipt.new_revision)} · cmd=${receipt.command_id} · reçu=${receipt.receipt_id}`;
      if (receipt.state === "rejected" || receipt.state === "blocked") {
        setFeedback({
          kind: "error",
          message: `${requestLabel} ${receipt.state === "rejected" ? "refusée" : "bloquée"}.`,
          details: receiptDetails,
        });
        return;
      }
      setFeedback({
        kind: "success",
        message: `${requestLabel} ${receipt.state === "accepted" ? "acceptée" : "traitée"}. L’état effectif est affiché dans le détail de l’exécution.`,
        details: receiptDetails,
      });
      onSuccess();
      return;
    } catch (err) {
      const details = extractErrorDetails(err);
      if (details.code === "RevisionConflict" && attemptIdx < 11) {
        nextRev += 1;
        continue;
      }
      if (isOutcomeUnknownError(details)) {
        setFeedback({
          kind: "outcome_unknown",
          operation: op,
          commandId: attemptCommandId,
          projectId,
          expectedRevision: nextRev,
          reason: details.message,
          inspectedReceipt: null,
        });
        return;
      }
      setFeedback({
        kind: "error",
        message: details.message,
      });
      return;
    }
  }
  setFeedback({
    kind: "error",
    message: "Le run a progressé plus vite que 12 tentatives consécutives ; réessayez ou annulez.",
  });
}

export async function inspectRunControlReceipt(
  transport: TransportAdapter,
  feedback: Extract<RunControlFeedbackState, { kind: "outcome_unknown" }>,
  setFeedback: (
    next: (prev: RunControlFeedbackState | null) => RunControlFeedbackState | null,
  ) => void,
): Promise<void> {
  try {
    const response = await transport.executeQuery("GetCommandReceipt", {
      project_id: feedback.projectId,
      payload: { command_id: feedback.commandId },
    });
    setFeedback((prev) =>
      prev?.kind === "outcome_unknown" && prev.commandId === feedback.commandId
        ? { ...prev, inspectedReceipt: response.result }
        : prev,
    );
  } catch (error) {
    const details = extractErrorDetails(error);
    setFeedback((prev) =>
      prev?.kind === "outcome_unknown" && prev.commandId === feedback.commandId
        ? { ...prev, inspectedReceipt: { error: details.message } }
        : prev,
    );
  }
}

export function useSpaceCommand(
  transport: TransportAdapter,
  onAfterReceipt?: (operation: OperationName, receipt: CommandReceipt) => void,
  onError?: (operation: OperationName, details: ReturnType<typeof extractErrorDetails>) => void,
  onNonSuccessReceipt?: (operation: OperationName, receipt: CommandReceipt) => void,
) {
  const [state, setState] = useState<SpaceCommandState>({ kind: "idle" });
  const inFlight = useRef(false);

  const sendEnvelope = useCallback(
    async (operation: OperationName, command: GuiCommandInput): Promise<CommandReceipt | null> => {
      if (inFlight.current) {
        return null;
      }
      inFlight.current = true;
      setState({ kind: "submitting", operation, commandId: command.command_id });
      try {
        const receipt = await transport.submitCommand(operation, command);
        setState({ kind: "receipt", operation, receipt, command });
        if (isSuccessReceiptState(receipt.state)) {
          onAfterReceipt?.(operation, receipt);
          return receipt;
        }
        onNonSuccessReceipt?.(operation, receipt);
        return null;
      } catch (error) {
        const details = extractErrorDetails(error);
        if (details.code === "StaleFence" || details.reasonCode === "STALE_AUTHORITY_GENERATION") {
          setState({
            kind: "stale_lineage",
            operation,
            command,
            message: details.message,
          });
        } else if (isOutcomeUnknownError(details) || details.code === null) {
          setState({
            kind: "outcome_unknown",
            operation,
            command,
            reason: details.message,
            inspectedReceipt: null,
          });
        } else if (details.retryClass === "after_backoff") {
          setState({
            kind: "retryable",
            operation,
            command,
            message: details.message,
          });
        } else {
          setState({
            kind: "refused",
            operation,
            command,
            code: details.code,
            reasonCode: details.reasonCode,
            message: details.message,
          });
        }
        onError?.(operation, details);
        return null;
      } finally {
        inFlight.current = false;
      }
    },
    [onAfterReceipt, onError, onNonSuccessReceipt, transport],
  );

  const submitReceipt = useCallback(
    async (
      operation: OperationName,
      options: {
        projectId?: string | null;
        aggregateId?: string;
        expectedRevision?: number;
        payload?: Record<string, unknown>;
      } = {},
    ): Promise<CommandReceipt | null> => {
      const command: GuiCommandInput = {
        project_id: options.projectId ?? null,
        aggregate_id: options.aggregateId ?? newUuid(),
        expected_revision: options.expectedRevision ?? 0,
        command_id: newUuid(),
        payload: options.payload ?? {},
      };
      return sendEnvelope(operation, command);
    },
    [sendEnvelope],
  );

  const submit = useCallback(
    async (
      operation: OperationName,
      options: {
        projectId?: string | null;
        aggregateId?: string;
        expectedRevision?: number;
        payload?: Record<string, unknown>;
      } = {},
    ): Promise<boolean> => {
      return (await submitReceipt(operation, options)) !== null;
    },
    [submitReceipt],
  );

  const retryPreserved = useCallback(async (): Promise<boolean> => {
    if (state.kind !== "retryable") {
      return false;
    }
    return (await sendEnvelope(state.operation, state.command)) !== null;
  }, [sendEnvelope, state]);

  const inspection = useRef(0);
  const inspectReceipt = useCallback(async (): Promise<void> => {
    if (state.kind !== "outcome_unknown") {
      return;
    }
    const request = ++inspection.current;
    try {
      const response = await transport.executeQuery("GetCommandReceipt", {
        project_id: state.command.project_id,
        payload: { command_id: state.command.command_id },
      });
      if (request !== inspection.current) return;
      setState((prev) =>
        prev.kind === "outcome_unknown" && prev.command.command_id === state.command.command_id
          ? { ...prev, inspectedReceipt: response.result }
          : prev,
      );
    } catch (error) {
      const details = extractErrorDetails(error);
      if (request !== inspection.current) return;
      setState((prev) =>
        prev.kind === "outcome_unknown" && prev.command.command_id === state.command.command_id
          ? { ...prev, inspectedReceipt: { error: details.message } }
          : prev,
      );
    }
  }, [state, transport]);

  return { state, submit, submitReceipt, retryPreserved, inspectReceipt };
}

function receiptBadgeClass(receiptState: CommandReceipt["state"]): string {
  switch (receiptState) {
    case "completed":
      return "badge badge-success";
    case "accepted":
      return "badge";
    case "blocked":
      return "badge badge-attention";
    case "rejected":
      return "badge badge-danger";
  }
}

function OutcomeUnknownReceiptCard({
  operation,
  commandId,
  expectedRevision,
  reason,
  inspectedReceipt,
  onInspectReceipt,
}: {
  operation: string;
  commandId: string;
  expectedRevision: number;
  reason: string;
  inspectedReceipt: unknown;
  onInspectReceipt?: (() => void) | undefined;
}) {
  return (
    <div className="space-receipt-card" role="alert">
      <div className="header-meta">
        <span className="badge badge-unknown">Issue inconnue — réconciliation requise</span>
        <span className="badge badge-danger">aucune réémission automatique</span>
      </div>
      <p className="space-receipt-note">
        La communication avec le service local a été interrompue ou a expiré après l&apos;envoi :
        l&apos;action a peut-être été enregistrée côté serveur. Relisez le reçu avant toute nouvelle
        action.
      </p>
      {onInspectReceipt ? (
        <Button className="control-button space-mt-2" onPress={onInspectReceipt}>
          Inspecter le reçu
        </Button>
      ) : null}
      <details className="space-muted space-mt-1">
        <summary>Détails techniques</summary>
        <div className="header-meta space-mt-1">
          <span className="mono">OutcomeUnknown</span>
          <span className="mono">{operation}</span>
          <span className="mono">cmd={commandId}</span>
          <span className="mono">expected_rev={String(expectedRevision)}</span>
          <span>{reason}</span>
        </div>
      </details>
      {inspectedReceipt !== null ? (
        <StructuredDataView title="Reçu relu" compact data={inspectedReceipt} />
      ) : null}
    </div>
  );
}

export function RunControlFeedbackBanner({
  feedback,
  testId,
  onInspectReceipt,
}: {
  feedback: RunControlFeedbackState | null;
  testId?: string;
  onInspectReceipt: () => void;
}) {
  if (!feedback) {
    return null;
  }
  if (feedback.kind === "outcome_unknown") {
    return (
      <div className="space-mt-2" data-testid={testId ?? "run-control-feedback"}>
        <OutcomeUnknownReceiptCard
          operation={feedback.operation}
          commandId={feedback.commandId}
          expectedRevision={feedback.expectedRevision}
          reason={feedback.reason}
          inspectedReceipt={feedback.inspectedReceipt}
          onInspectReceipt={onInspectReceipt}
        />
      </div>
    );
  }
  return (
    <div
      className={
        feedback.kind === "error" ? "space-error-box space-mt-2" : "space-receipt-card space-mt-2"
      }
      role={feedback.kind === "error" ? "alert" : "status"}
      data-testid={testId ?? "run-control-feedback"}
    >
      <span>{feedback.message}</span>
      {feedback.details ? (
        <details>
          <summary>Détails de la demande</summary>
          <p className="mono">{feedback.details}</p>
        </details>
      ) : null}
    </div>
  );
}

export function CommandFeedbackBox({
  state,
  testId,
  onRetryPreserved,
  onInspectReceipt,
}: {
  state: SpaceCommandState;
  testId: string;
  onRetryPreserved?: () => void;
  onInspectReceipt?: () => void;
}) {
  return (
    <div className="space-feedback" data-testid={testId} aria-live="polite">
      {state.kind === "submitting" ? (
        <p className="badge" role="status">
          Envoi en cours…
          <span className="sr-only">
            Soumission {state.operation} (command_id={state.commandId})
          </span>
        </p>
      ) : null}
      {state.kind === "receipt" ? (
        <div className="space-receipt-card" role="status">
          <div className="header-meta">
            <span className={receiptBadgeClass(state.receipt.state)}>
              {formatReceiptStateLabel(state.receipt.state)}
            </span>
            <span className="space-muted">Révision {String(state.receipt.new_revision)}</span>
          </div>
          <details className="space-muted space-mt-1">
            <summary>Détails techniques</summary>
            <div className="header-meta space-mt-1">
              <span className="mono">
                {state.operation} · {state.receipt.state}
              </span>
              <span className="mono">receipt={state.receipt.receipt_id}</span>
              <span className="mono">cmd={state.receipt.command_id}</span>
              <span className="mono">rev={String(state.receipt.new_revision)}</span>
              {state.receipt.result_ref ? (
                <span className="mono">ref={state.receipt.result_ref}</span>
              ) : null}
            </div>
          </details>
        </div>
      ) : null}
      {state.kind === "outcome_unknown" ? (
        <OutcomeUnknownReceiptCard
          operation={state.operation}
          commandId={state.command.command_id}
          expectedRevision={state.command.expected_revision}
          reason={state.reason}
          inspectedReceipt={state.inspectedReceipt}
          onInspectReceipt={onInspectReceipt}
        />
      ) : null}
      {state.kind === "stale_lineage" ? (
        <p className="badge badge-danger" role="alert">
          Session du service obsolète : actualisez l&apos;état avant de réessayer ({state.message}).
        </p>
      ) : null}
      {state.kind === "retryable" ? (
        <div className="header-meta" role="alert">
          <span className="badge badge-attention">
            Service temporairement indisponible : {state.message}
          </span>
          {onRetryPreserved ? (
            <Button className="control-button" onPress={onRetryPreserved}>
              Reprendre avec la même clé d&apos;idempotence
            </Button>
          ) : null}
        </div>
      ) : null}
      {state.kind === "refused" ? (
        <div className="space-error-box" role="alert">
          <div>
            <strong>Action refusée :</strong> {state.message}
            <details className="space-muted space-mt-1">
              <summary>Détails techniques</summary>
              <span className="mono">
                Refus {state.code}
                {state.reasonCode ? `/${state.reasonCode}` : ""} sur {state.operation}
              </span>
            </details>
          </div>
        </div>
      ) : null}
    </div>
  );
}

export function QueryStateView<T>({
  reading,
  emptyCheck,
  emptyLabel,
  loadingLabel = "Chargement…",
  errorLabel,
  onRetry,
  children,
}: {
  reading: Reading<T>;
  emptyCheck: (data: T) => boolean;
  emptyLabel: string;
  loadingLabel?: string;
  errorLabel?: string;
  onRetry?: () => void;
  children: (data: T) => ReactNode;
}) {
  if (reading.state === "loading") {
    return <Skeleton variant="inline" label={loadingLabel} />;
  }
  if (reading.state === "error") {
    return (
      <div className="space-error-box" role="alert">
        <div>
          {errorLabel ??
            (reading.code === "CapabilityDenied"
              ? "Accès refusé pour cette ressource."
              : reading.code === "InternalFailure" &&
                  /service indisponible/i.test(reading.message ?? "")
                ? "Le service est indisponible."
                : "Impossible de charger cette ressource.")}
          {reading.code && (
            <details className="space-muted">
              <summary>Détails techniques</summary>
              <code>{reading.code}</code>
            </details>
          )}
        </div>
        {onRetry ? (
          <Button className="control-button" onPress={onRetry}>
            Réessayer la lecture
          </Button>
        ) : null}
      </div>
    );
  }
  if (emptyCheck(reading.data)) {
    return <p className="space-empty-note">{emptyLabel}</p>;
  }
  return <>{children(reading.data)}</>;
}

export function SpaceSubNav({
  label,
  items,
  activeId,
  onChange,
}: {
  label: string;
  items: ReadonlyArray<{ id: string; label: string }>;
  activeId: string;
  onChange: (id: string) => void;
}) {
  return (
    <nav className="space-subnav" aria-label={label}>
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          className="control-button"
          aria-pressed={item.id === activeId}
          data-selected={item.id === activeId}
          onClick={() => {
            onChange(item.id);
          }}
        >
          {item.label}
        </button>
      ))}
    </nav>
  );
}

export const SENSITIVE_PARITY_COMMANDS: ReadonlySet<OperationName> = new Set<OperationName>([
  "StopDaemon",
  "RestoreBackup",
  "PurgeHistory",
  "RevokeSubject",
  "SuspendSubject",
  "CancelRun",
  "CancelMission",
  "DisconnectAccount",
  "RetireWorktree",
  "RevokeSecretReference",
  "RevokeRoleVersion",
  "RevokeSkillVersion",
  "RevokeAutomationVersion",
  "DeprecateRoleVersion",
  "DeprecateSkillVersion",
  "DeprecateAutomationVersion",
  "StopProcess",
  "ReleaseTerminal",
  "RemoveAssignment",
  "ResolveActionOutcome",
  "ResolveActionApproval",
]);

function isCreationOperation(operation: OperationName): boolean {
  return (
    operation.startsWith("Create") ||
    operation.startsWith("Request") ||
    operation === "BeginSecretImport" ||
    operation === "DeclareWorkIntent" ||
    operation === "DiscoverResources" ||
    operation === "RecordDiscoveryDecision" ||
    operation === "ConnectAccount" ||
    operation === "AssignDocumentScope" ||
    operation === "PurgeHistory" ||
    operation === "PrepareIntegration" ||
    operation === "RepairAutomation" ||
    operation === "ImportAutomationData"
  );
}

function defaultPayloadTemplate(operation: OperationName, projectId: string | null): string {
  switch (operation) {
    case "StopDaemon":
      return JSON.stringify({ reason: "", drain_timeout_ms: 5000 }, null, 2);
    case "PurgeHistory":
      return JSON.stringify({ scope_kind: "user", scope_id: "default", reason: "" }, null, 2);
    case "ReadSettings":
      return JSON.stringify(
        projectId
          ? { scope_kind: "project", scope_id: projectId }
          : { scope_kind: "user", scope_id: "default" },
        null,
        2,
      );
    case "GetCommandReceipt":
      return JSON.stringify({ command_id: "" }, null, 2);
    case "GetRun":
      return JSON.stringify({ run_id: "" }, null, 2);
    case "ResolveActionOutcome":
      return JSON.stringify({ action_id: "", disposition: "abandon_effect", reason: "" }, null, 2);
    case "ReconcileAction":
      return JSON.stringify(
        { action_id: "", outcome: "confirmed_failure_no_effect", reason: "" },
        null,
        2,
      );
    case "ValidateBackup":
      return JSON.stringify({ backup_id: "" }, null, 2);
    case "RestoreBackup":
      return JSON.stringify({ backup_id: "", confirm_exclusive_recovery: true }, null, 2);
    default:
      return "{}";
  }
}

export function ParityOperationDrawer({
  spaceId,
  transport,
  projectId = null,
  defaultAggregateId = null,
  groupFilter,
}: {
  spaceId: SpaceId;
  transport: TransportAdapter;
  projectId?: string | null;
  defaultAggregateId?: string | null;
  groupFilter?: readonly ParityGroupId[];
}) {
  const editorTitleId = useId();
  const allGroups = getParityGroupsForSpace(spaceId);
  const groups = groupFilter ? allGroups.filter((g) => groupFilter.includes(g.id)) : allGroups;
  const [selectedOp, setSelectedOp] = useState<MappedOperation | null>(null);
  const [projectInput, setProjectInput] = useState(projectId ?? "");
  const [aggregateInput, setAggregateInput] = useState(defaultAggregateId ?? "");
  const [revisionInput, setRevisionInput] = useState("0");
  const [payloadText, setPayloadText] = useState("{}");
  const [destructiveConfirmed, setDestructiveConfirmed] = useState(false);
  const [validationError, setValidationError] = useState<string | null>(null);
  const [queryPreview, setQueryPreview] = useState<unknown>(null);

  const [streamState, setStreamState] = useState<{
    sub: StreamSubscription;
    cursor: EventCursor;
  } | null>(null);
  const [streamEvents, setStreamEvents] = useState<GuiStreamNotification[]>([]);
  const streamSubRef = useRef<StreamSubscription | null>(null);
  const cmd = useSpaceCommand(transport);

  useEffect(() => {
    return () => {
      streamSubRef.current?.close();
      streamSubRef.current = null;
    };
  }, []);

  const selectOperation = (mapped: MappedOperation): void => {
    setSelectedOp(mapped);
    setProjectInput(projectId ?? "");
    if (mapped.kind === "command") {
      setAggregateInput(
        isCreationOperation(mapped.operation) ? newUuid() : (defaultAggregateId ?? ""),
      );
    } else {
      setAggregateInput(defaultAggregateId ?? "");
    }
    setRevisionInput("0");
    setPayloadText(defaultPayloadTemplate(mapped.operation, projectId));
    setDestructiveConfirmed(false);
    setValidationError(null);
    setQueryPreview(null);
  };

  const stopStream = (): void => {
    streamSubRef.current?.close();
    streamSubRef.current = null;
    setStreamState(null);
  };

  const isSensitive =
    selectedOp !== null &&
    selectedOp.kind === "command" &&
    SENSITIVE_PARITY_COMMANDS.has(selectedOp.operation);

  const executeSelected = async (): Promise<void> => {
    if (!selectedOp) {
      return;
    }
    setValidationError(null);

    let parsedPayload: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(payloadText);
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
        setValidationError("Le payload JSON doit être un objet JSON (ex: {}).");
        return;
      }
      parsedPayload = parsed as Record<string, unknown>;
    } catch {
      setValidationError("Payload JSON syntaxiquement invalide.");
      return;
    }

    const effectiveProject = projectInput.trim() ? projectInput.trim() : null;
    if (effectiveProject && !isValidUuid(effectiveProject)) {
      setValidationError("project_id doit être un UUID valide ou vide.");
      return;
    }

    if (selectedOp.kind === "command") {
      if (isSensitive && !destructiveConfirmed) {
        setValidationError(
          `Confirmation explicite requise avant d'exécuter l'acte sensible ${selectedOp.operation}.`,
        );
        return;
      }
      const agg = aggregateInput.trim();
      if (!isValidUuid(agg)) {
        setValidationError("aggregate_id doit être un UUID valide non nul.");
        return;
      }
      const parsedRev = Number(revisionInput.trim());
      if (!Number.isSafeInteger(parsedRev) || parsedRev < 0) {
        setValidationError("expected_revision doit être un entier >= 0.");
        return;
      }
      await cmd.submit(selectedOp.operation, {
        projectId: effectiveProject,
        aggregateId: agg,
        expectedRevision: parsedRev,
        payload: parsedPayload,
      });
      return;
    }

    if (selectedOp.kind === "stream") {
      stopStream();
      setStreamEvents([]);
      const agg = aggregateInput.trim();
      try {
        const sub = await transport.subscribeEvents(
          {
            project_id: effectiveProject,
            aggregate_id: agg.length > 0 ? agg : null,
            batch_limit: 20,
          },
          (notification) => {
            setStreamEvents((prev) => [...prev, notification].slice(-20));
          },
        );
        streamSubRef.current = sub;
        setStreamState({ sub, cursor: sub.cursor });
        setQueryPreview(
          `Abonnement SubscribeEvents actif (stream=${sub.cursor.stream_id}, seq=${String(sub.cursor.sequence)}).`,
        );
      } catch (error) {
        const details = extractErrorDetails(error);
        setValidationError(`Erreur SubscribeEvents : ${details.message}`);
      }
      return;
    }

    const query: GuiQueryInput = { project_id: effectiveProject, payload: parsedPayload };
    try {
      const response = await transport.executeQuery(selectedOp.operation, query);
      setQueryPreview(response.result);
    } catch (error) {
      const details = extractErrorDetails(error);
      setValidationError(`${selectedOp.operation} → erreur : ${details.message}`);
    }
  };

  return (
    <details className="space-parity-drawer">
      <summary>Commandes avancées</summary>
      <p className="space-muted">
        Parité catalogue · {groups.length} groupes ·{" "}
        {groups.reduce((acc, g) => acc + g.operations.length, 0)} correspondances
      </p>
      <div className="space-parity-list">
        {groups.map((group) => (
          <div key={group.id} className="space-parity-group">
            <div className="header-meta">
              <span className="badge mono">{group.id}</span>
              <span>{group.title}</span>
            </div>
            <div className="space-parity-ops">
              {group.operations.map((op) => (
                <Button
                  key={`${group.id}-${op.operation}`}
                  className="control-button mono"
                  onPress={() => {
                    selectOperation(op);
                  }}
                >
                  {op.operation} ({op.tauriCommand})
                </Button>
              ))}
            </div>
          </div>
        ))}
      </div>

      {selectedOp ? (
        <section className="space-parity-editor" aria-labelledby={editorTitleId}>
          <div className="panel-header">
            <h4 id={editorTitleId} className="panel-title mono">
              {selectedOp.operation} ({selectedOp.kind} · {selectedOp.tauriCommand})
            </h4>
            <Button
              className="control-button"
              onPress={() => {
                setSelectedOp(null);
              }}
            >
              Fermer éditeur
            </Button>
          </div>

          <div className="space-form-grid">
            <label className="space-field">
              <span>project_id (UUID ou vide)</span>
              <input
                className="control-input mono"
                value={projectInput}
                onChange={(e) => {
                  setProjectInput(e.currentTarget.value);
                }}
              />
            </label>
            {selectedOp.kind !== "query" ? (
              <label className="space-field">
                <span>aggregate_id (UUID)</span>
                <input
                  className="control-input mono"
                  value={aggregateInput}
                  onChange={(e) => {
                    setAggregateInput(e.currentTarget.value);
                  }}
                />
              </label>
            ) : null}
            {selectedOp.kind === "command" ? (
              <label className="space-field">
                <span>expected_revision</span>
                <input
                  type="number"
                  min={0}
                  className="control-input mono"
                  value={revisionInput}
                  onChange={(e) => {
                    setRevisionInput(e.currentTarget.value);
                  }}
                />
              </label>
            ) : null}
          </div>

          {selectedOp.kind !== "stream" ? (
            <label className="space-field">
              <span>Payload JSON typé</span>
              <textarea
                className="control-input mono"
                rows={4}
                value={payloadText}
                onChange={(e) => {
                  setPayloadText(e.currentTarget.value);
                }}
              />
            </label>
          ) : null}

          {isSensitive ? (
            <div className="space-warning-box" role="alert">
              <label className="space-checkbox">
                <input
                  type="checkbox"
                  checked={destructiveConfirmed}
                  onChange={(e) => {
                    setDestructiveConfirmed(e.currentTarget.checked);
                  }}
                />
                <span>
                  Je confirme l&apos;exécution explicite de l&apos;acte sensible{" "}
                  <code>{selectedOp.operation}</code>
                </span>
              </label>
            </div>
          ) : null}

          <div className="space-actions">
            <Button
              className="control-button control-button-primary"
              isDisabled={isSensitive && !destructiveConfirmed}
              onPress={() => {
                void executeSelected();
              }}
            >
              Exécuter l&apos;opération
            </Button>
            {streamState ? (
              <>
                <span className="badge badge-success mono">
                  flux seq={String(streamState.cursor.sequence)}
                </span>
                <Button className="control-button" onPress={stopStream}>
                  Arrêter l&apos;abonnement
                </Button>
              </>
            ) : null}
          </div>
        </section>
      ) : null}

      {validationError ? (
        <p className="badge badge-danger space-mt-2" role="alert">
          {validationError}
        </p>
      ) : null}

      {queryPreview !== null ? (
        <div className="space-mt-2" role="status" aria-live="polite">
          {typeof queryPreview === "string" ? (
            <p className="space-muted">{queryPreview}</p>
          ) : (
            <StructuredDataView
              title="Résultat de la requête"
              compact
              includeIdentifiers
              data={queryPreview}
            />
          )}
        </div>
      ) : null}

      {streamEvents.length > 0 ? (
        <div className="space-mt-2" role="status" aria-live="polite">
          <StructuredDataView
            title="Événements du flux"
            compact
            includeIdentifiers
            data={streamEvents}
          />
        </div>
      ) : null}

      <CommandFeedbackBox
        state={cmd.state}
        testId={`parity-feedback-${spaceId}`}
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />
    </details>
  );
}
