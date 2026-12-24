// SPDX-License-Identifier: Apache-2.0

import { useCallback, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { HumanTime } from "../../components/ui/HumanTime";
import { AiLogicAssistButton } from "../../components/ui/AiLogicAssistModal";
import { StructuredDetailModal } from "../../components/ui/StructuredDetailModal";
import { TechnicalDetails } from "../../components/ui/TechnicalDetails";
import { SmartField } from "../../components/SmartField";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import { formatReadableWorkspaceLabel, formatWorkspaceScopeTooltip } from "../../ipc/webBridge";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import {
  CommandFeedbackBox,
  QueryStateView,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  decodeSecretRefs,
  formatApprovalReason,
  formatApprovalScope,
  formatEnumLabel,
  isValidUuid,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "../shared";
import { decodeDaemonMeta } from "./settingsReads";

const LOCAL_FALLBACK_POLICY = "policy.local.fallback.v1";

type GuardHealthSummary = {
  readonly guardMode: string;
  readonly healthStatus: string;
  readonly mappingProfile: string;
  readonly capabilities: string[];
};

type GuardMappingProfileChoice = "none_accepted" | "unleash.guard_mapping.approval_v1";

type GuardConfigView = {
  readonly guardMode: "broker_only" | "guard_optional" | "guard_required";
  readonly transport: "none" | "https_tls" | "https_mtls" | "http";
  readonly endpoint: string;
  readonly secretRefId: string;
  readonly fallbackPolicyRef: string;
  readonly guardMappingProfile: GuardMappingProfileChoice;
  readonly revision: number;
};

type PolicySummaryView = {
  readonly effectiveIsolationMode: "standard" | "strict" | null;
  readonly globalPolicyRevision: number | null;
  readonly projectPolicyRevision: number | null;
  readonly activeSuspensionsCount: number;
  readonly activeRevocationsCount: number;
  readonly guardConfig: GuardConfigView | null;
};

type PendingApprovalItem = {
  readonly actionId: string;
  readonly projectId: string | null;
  readonly scopeKey: string;
  readonly state: string;
  readonly classification: string;
  readonly approvalScope: string | null;
  readonly payloadHash: string;
  readonly reason: string;
  readonly revision: number;
  readonly requestedAtMs: number | null;
  readonly expiresAtMs: number | null;
  readonly commandSummary: string | null;
};

function decodePendingApprovals(value: unknown): PendingApprovalItem[] {
  return decodeRecordList(value, ["items", "pending_unknown_actions"]).flatMap((rec) => {
    const actionId = readOptionalString(rec, "action_id");
    const state = readString(rec, "state", "");
    if (!actionId || state !== "approval_required") {
      return [];
    }
    return [
      {
        actionId,
        projectId: readOptionalString(rec, "project_id"),
        scopeKey: readString(rec, "scope_key", "external_effect"),
        state,
        classification: readString(rec, "classification", "external_effect"),
        approvalScope: readOptionalString(rec, "approval_scope"),
        payloadHash: readString(rec, "payload_hash", ""),
        reason: readString(rec, "reason", "Approbation humaine requise"),
        revision: readNumber(rec, "revision", 1),
        requestedAtMs:
          readOptionalNumber(rec, "requested_at_ms") ?? readOptionalNumber(rec, "created_at_ms"),
        expiresAtMs: readOptionalNumber(rec, "expires_at_ms"),
        commandSummary:
          readOptionalString(rec, "command_summary") ?? readOptionalString(rec, "target_summary"),
      },
    ];
  });
}

function decodeGuardHealth(value: unknown): GuardHealthSummary {
  if (value === null) {
    return {
      guardMode: "broker_only",
      healthStatus: "unknown",
      mappingProfile: "none_accepted",
      capabilities: [],
    };
  }
  const rec = asRecord(value);
  const caps = Array.isArray(rec.capabilities)
    ? rec.capabilities.filter((c): c is string => typeof c === "string")
    : [];
  return {
    guardMode: readString(rec, "guard_mode", "broker_only"),
    healthStatus: readString(rec, "health_status", "unknown"),
    mappingProfile: readString(rec, "guard_mapping_profile", "none_accepted"),
    capabilities: caps,
  };
}

function normalizeGuardMode(raw: string | null): GuardConfigView["guardMode"] {
  if (raw === "guard_optional" || raw === "guard_required") {
    return raw;
  }
  return "broker_only";
}

function normalizeGuardTransport(raw: string | null): GuardConfigView["transport"] {
  if (raw === "https_tls" || raw === "https_mtls" || raw === "http") {
    return raw;
  }
  return "none";
}

function normalizeGuardMappingProfile(raw: string | null): GuardMappingProfileChoice {
  if (raw === "unleash.guard_mapping.approval_v1") {
    return raw;
  }
  return "none_accepted";
}

function decodePolicySummary(value: unknown): PolicySummaryView {
  const rec = asRecord(value);
  const rawMode = readOptionalString(rec, "effective_isolation_mode");
  const effectiveIsolationMode = rawMode === "standard" || rawMode === "strict" ? rawMode : null;
  const globalPolicy = asOptionalRecord(rec.global_policy);
  const projectPolicy = asOptionalRecord(rec.project_policy);
  const rawGuard = asOptionalRecord(rec.guard_config);
  const guardConfig: GuardConfigView | null = rawGuard
    ? {
        guardMode: normalizeGuardMode(readOptionalString(rawGuard, "guard_mode")),
        transport: normalizeGuardTransport(readOptionalString(rawGuard, "transport")),
        endpoint: readString(rawGuard, "endpoint", ""),
        secretRefId: readString(rawGuard, "secret_ref_id", ""),
        fallbackPolicyRef: readString(rawGuard, "fallback_policy_ref", ""),
        guardMappingProfile: normalizeGuardMappingProfile(
          readOptionalString(rawGuard, "guard_mapping_profile"),
        ),
        revision: readNumber(rawGuard, "revision", 0),
      }
    : null;
  return {
    effectiveIsolationMode,
    globalPolicyRevision: globalPolicy ? readOptionalNumber(globalPolicy, "revision") : null,
    projectPolicyRevision: projectPolicy ? readOptionalNumber(projectPolicy, "revision") : null,
    activeSuspensionsCount: readNumber(rec, "active_suspensions_count", 0),
    activeRevocationsCount: readNumber(rec, "active_revocations_count", 0),
    guardConfig,
  };
}

export function GuardSettings({ transport }: { transport: TransportAdapter }) {
  const { dataWorkspaceScope, remoteSession } = useRuntimeContext();
  const readOnlySession = remoteSession?.read_only === true;
  const activeWorkspaceLabel = dataWorkspaceScope
    ? formatReadableWorkspaceLabel(dataWorkspaceScope.label, dataWorkspaceScope.slug)
    : null;
  const activeWorkspaceTooltip = dataWorkspaceScope
    ? formatWorkspaceScopeTooltip(dataWorkspaceScope)
    : null;
  const [attempt, setAttempt] = useState(0);
  const [policyScopeKind, setPolicyScopeKind] = useState<"project" | "global">("project");
  const [targetIsolationEdit, setTargetIsolation] = useState<{
    scope: string;
    mode: "strict" | "standard";
  } | null>(null);
  const [subjectId, setSubjectId] = useState("");
  const [subjectKind, setSubjectKind] = useState<
    | "agent"
    | "actor"
    | "provider_account"
    | "connector_account"
    | "skill"
    | "automation"
    | "client"
    | "workflow"
  >("agent");
  const [suspendReason, setSuspendReason] = useState("Suspension préventive");
  const [examinedApprovalId, setExaminedApprovalId] = useState<string | null>(null);
  const [inspectGuardOpen, setInspectGuardOpen] = useState(false);
  const lastSubmittedApprovalIdRef = useRef<string | null>(null);
  const [approvalReason, setApprovalReason] = useState("");
  const [approvalResolutionNotice, setApprovalResolutionNotice] = useState<string | null>(null);
  const [guardModeEdit, setGuardModeEdit] = useState<GuardConfigView["guardMode"] | null>(null);
  const [guardTransportEdit, setGuardTransportEdit] = useState<GuardConfigView["transport"] | null>(
    null,
  );
  const [guardEndpointEdit, setGuardEndpointEdit] = useState<string | null>(null);
  const [guardSecretRefEdit, setGuardSecretRefEdit] = useState<string | null>(null);
  const [guardFallbackEdit, setGuardFallbackEdit] = useState<string | null>(null);
  const [guardMappingEdit, setGuardMappingEdit] = useState<GuardMappingProfileChoice | null>(null);
  const [guardConfigReason, setGuardConfigReason] = useState(
    "Configuration AI-Guard depuis Settings",
  );
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const daemonRead = useIpcRead(transport, "GetDaemonStatus", emptyReq, decodeDaemonMeta, attempt);
  const projectsDir = useProjectDirectory(transport, null, attempt);
  const activeProject = projectsDir.selectedProjectId;
  const policyTarget = policyScopeKind === "project" ? activeProject : "global";

  const policyReq = useMemo<GuiQueryInput>(
    () => ({ project_id: policyScopeKind === "project" ? activeProject : null, payload: {} }),
    [activeProject, policyScopeKind],
  );

  const guardRead = useIpcRead(transport, "ReadGuardHealth", emptyReq, decodeGuardHealth, attempt);
  const policyRead = useIpcRead(
    transport,
    "ReadPolicySummary",
    policyReq,
    decodePolicySummary,
    attempt,
  );
  const recoveryApprovalsRead = useIpcRead(
    transport,
    "InspectRecovery",
    emptyReq,
    decodePendingApprovals,
    attempt,
  );
  const guardSecretsReq = useMemo<GuiQueryInput>(
    () => ({ project_id: null, payload: { scope_kind: "user" } }),
    [],
  );
  const secretRefsRead = useIpcRead(
    transport,
    "GetSecretReferenceStatus",
    guardSecretsReq,
    decodeSecretRefs,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(
    transport,
    (op) => {
      if (op === "ResolveActionApproval") {
        setExaminedApprovalId(null);
        setApprovalReason("");
        setApprovalResolutionNotice(null);
      }
      refresh();
    },
    (op, details) => {
      if (
        op === "ResolveActionApproval" &&
        (details.code === "RevisionConflict" ||
          details.reasonCode === "TERMINAL_IMMUTABLE" ||
          details.reasonCode === "TerminalImmutable")
      ) {
        const conflictedId = lastSubmittedApprovalIdRef.current ?? examinedApprovalId;
        setExaminedApprovalId(null);
        setApprovalReason("");
        refresh();
        if (conflictedId) {
          void transport
            .executeQuery("InspectRecovery", { project_id: null, payload: {} })
            .then((resp) => {
              const found = decodeRecordList(resp.result, [
                "items",
                "pending_unknown_actions",
              ]).find((rec) => readOptionalString(rec, "action_id") === conflictedId);
              if (found) {
                const stateLabel = formatEnumLabel(readString(found, "state", "résolue"));
                const disp = readOptionalString(found, "disposition");
                const dispReason = readOptionalString(found, "disposition_reason");
                setApprovalResolutionNotice(
                  `Cette demande a déjà été tranchée par un autre opérateur : état = ${stateLabel}${
                    disp ? ` (${formatEnumLabel(disp)})` : ""
                  }${dispReason ? ` · motif : ${dispReason}` : ""}.`,
                );
              } else {
                setApprovalResolutionNotice(
                  "Cette demande a déjà été tranchée par un autre opérateur et retirée de la file.",
                );
              }
            })
            .catch(() => {
              setApprovalResolutionNotice(
                "Cette demande a déjà été tranchée par un autre opérateur ; la file a été rechargée.",
              );
            });
        }
      }
    },
  );

  const authorityGeneration =
    daemonRead.state === "ready" ? daemonRead.data.authorityGeneration : null;
  const policySummary = policyRead.state === "ready" ? policyRead.data : null;
  const loadedGuardCfg = policySummary?.guardConfig ?? null;
  const targetIsolation =
    targetIsolationEdit?.scope === policyTarget
      ? targetIsolationEdit.mode
      : (policySummary?.effectiveIsolationMode ?? "standard");
  const effectiveGuardMode = guardModeEdit ?? loadedGuardCfg?.guardMode ?? "broker_only";
  const effectiveGuardTransport = guardTransportEdit ?? loadedGuardCfg?.transport ?? "none";
  const effectiveGuardEndpoint = guardEndpointEdit ?? loadedGuardCfg?.endpoint ?? "";
  const effectiveGuardSecretRef = guardSecretRefEdit ?? loadedGuardCfg?.secretRefId ?? "";
  const effectiveGuardFallback = guardFallbackEdit ?? loadedGuardCfg?.fallbackPolicyRef ?? "";
  const effectiveGuardMappingProfile: GuardMappingProfileChoice =
    guardMappingEdit ?? loadedGuardCfg?.guardMappingProfile ?? "none_accepted";
  const secretRefs = useMemo(
    () => (secretRefsRead.state === "ready" ? secretRefsRead.data : []),
    [secretRefsRead],
  );
  const approvals = useMemo(
    () => (recoveryApprovalsRead.state === "ready" ? recoveryApprovalsRead.data : []),
    [recoveryApprovalsRead],
  );
  const examinedApproval = useMemo(
    () => approvals.find((a) => a.actionId === examinedApprovalId) ?? null,
    [approvals, examinedApprovalId],
  );
  const submittingCmd = cmd.state.kind === "submitting";
  const canSubmitPolicy =
    !readOnlySession &&
    !submittingCmd &&
    policyRead.state === "ready" &&
    (policyScopeKind === "global"
      ? Boolean(authorityGeneration && isValidUuid(authorityGeneration))
      : Boolean(activeProject && isValidUuid(activeProject)));
  const canSubmitGuardConfig = Boolean(
    !readOnlySession &&
    !submittingCmd &&
    policyRead.state === "ready" &&
    authorityGeneration &&
    isValidUuid(authorityGeneration) &&
    guardConfigReason.trim().length > 0 &&
    (effectiveGuardMode !== "guard_optional" || effectiveGuardFallback === LOCAL_FALLBACK_POLICY),
  );

  return (
    <section className="panel-card space-panel" aria-label="Politiques, AI-Guard et Isolation">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Protections</h3>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser les protections
        </Button>
      </div>

      <section className="space-subcard guard-approvals" aria-label="File d'approbations">
        <h4>File d&apos;approbations</h4>
        {approvalResolutionNotice ? (
          <div
            className="space-warning-box space-mb-2"
            role="status"
            data-testid="approval-concurrent-notice"
          >
            <span>{approvalResolutionNotice}</span>
          </div>
        ) : null}
        <QueryStateView
          reading={recoveryApprovalsRead}
          emptyCheck={(items) => items.length === 0}
          emptyLabel="Aucune action en attente d'approbation humaine."
          onRetry={refresh}
        >
          {(items) => (
            <ul className="space-list">
              {items.map((item) => {
                const projMatch = item.projectId
                  ? projectsDir.projects.find((p) => p.id === item.projectId)
                  : undefined;
                const targetLabel =
                  projMatch?.name ?? (item.projectId ? "Projet vérifié" : "Portée globale");
                const requestedAtLabel = item.requestedAtMs
                  ? new Date(item.requestedAtMs).toLocaleString("fr-FR")
                  : null;
                const expiresAtLabel = item.expiresAtMs
                  ? new Date(item.expiresAtMs).toLocaleString("fr-FR")
                  : null;
                const humanReason = formatApprovalReason(item.reason, item.commandSummary);
                const isExamined = examinedApproval?.actionId === item.actionId;
                return (
                  <li key={item.actionId} className="space-list-row" data-selected={isExamined}>
                    <div>
                      <strong>{humanReason}</strong>
                      <p className="space-subtitle">
                        {targetLabel} · {formatEnumLabel(item.classification)}
                      </p>
                      {activeWorkspaceLabel && activeWorkspaceTooltip ? (
                        <p
                          className="space-subtitle"
                          data-testid="guard-approval-workspace-badge"
                          title={activeWorkspaceTooltip}
                        >
                          <span className="badge">Workspace : {activeWorkspaceLabel}</span>
                        </p>
                      ) : null}
                      {expiresAtLabel ? (
                        <p className="space-subtitle">
                          Échéance{" "}
                          {item.expiresAtMs ? (
                            <HumanTime value={item.expiresAtMs} />
                          ) : (
                            expiresAtLabel
                          )}
                        </p>
                      ) : null}
                      {!isExamined ? (
                        <TechnicalDetails
                          title="Détails techniques"
                          entries={[
                            {
                              label: "Identifiant d’action",
                              value: item.actionId,
                              copyable: true,
                            },
                            {
                              label: "Projet",
                              value: item.projectId ? `Projet ${item.projectId}` : null,
                              copyable: Boolean(item.projectId),
                            },
                            { label: "Demandée le", value: requestedAtLabel, mono: false },
                            { label: "État", value: formatEnumLabel(item.state), mono: false },
                          ]}
                        />
                      ) : null}
                    </div>
                    <Button
                      className="control-button"
                      aria-expanded={isExamined}
                      onPress={() => {
                        setExaminedApprovalId((prev) =>
                          prev === item.actionId ? null : item.actionId,
                        );
                        setApprovalReason("");
                      }}
                    >
                      {isExamined ? "Masquer" : "Examiner"}
                    </Button>
                  </li>
                );
              })}
            </ul>
          )}
        </QueryStateView>

        {examinedApproval ? (
          <div className="space-receipt-card space-mt-2" data-testid="approval-examine-panel">
            <dl className="space-kv-list">
              <div>
                <dt>Demande</dt>
                <dd>
                  {formatApprovalReason(examinedApproval.reason, examinedApproval.commandSummary)}
                </dd>
              </div>
              {examinedApproval.commandSummary ? (
                <div>
                  <dt>Opération demandée</dt>
                  <dd className="mono">{examinedApproval.commandSummary}</dd>
                </div>
              ) : null}
              <div>
                <dt>Périmètre</dt>
                <dd>
                  {formatApprovalScope(
                    examinedApproval.approvalScope ?? examinedApproval.scopeKey,
                    examinedApproval.projectId
                      ? projectsDir.projects.find((p) => p.id === examinedApproval.projectId)?.name
                      : null,
                  )}
                </dd>
              </div>
              {activeWorkspaceLabel && activeWorkspaceTooltip ? (
                <div data-testid="approval-examine-workspace" title={activeWorkspaceTooltip}>
                  <dt>Workspace</dt>
                  <dd>
                    <span className="badge">{activeWorkspaceLabel}</span>
                  </dd>
                </div>
              ) : null}
            </dl>
            <TechnicalDetails
              title="Détails techniques"
              className="space-mt-2"
              entries={[
                { label: "Action", value: examinedApproval.actionId, copyable: true },
                {
                  label: "Périmètre technique",
                  value: examinedApproval.approvalScope ?? examinedApproval.scopeKey,
                  copyable: true,
                },
                {
                  label: "Empreinte de vérification",
                  value: examinedApproval.payloadHash,
                  copyable: true,
                },
                { label: "Révision", value: examinedApproval.revision },
              ]}
            />
            <label className="space-field space-mt-2">
              <span>Motif décision approbation (obligatoire)</span>
              <input
                className="control-input"
                value={approvalReason}
                placeholder="Saisissez le motif explicite de votre approbation ou refus…"
                onChange={(e) => {
                  setApprovalReason(e.currentTarget.value);
                }}
              />
            </label>
            <div className="space-actions space-mt-2">
              <Button
                className="control-button control-button-primary"
                isDisabled={readOnlySession || submittingCmd || !approvalReason.trim()}
                isPending={submittingCmd}
                onPress={() => {
                  lastSubmittedApprovalIdRef.current = examinedApproval.actionId;
                  void cmd.submit("ResolveActionApproval", {
                    projectId: examinedApproval.projectId,
                    aggregateId: examinedApproval.actionId,
                    expectedRevision: examinedApproval.revision,
                    payload: {
                      action_id: examinedApproval.actionId,
                      approval_scope: examinedApproval.approvalScope ?? examinedApproval.scopeKey,
                      payload_digest: examinedApproval.payloadHash,
                      decision: "approve",
                      reason: approvalReason.trim(),
                    },
                  });
                }}
              >
                Approuver
              </Button>
              <Button
                className="control-button"
                isDisabled={readOnlySession || submittingCmd || !approvalReason.trim()}
                isPending={submittingCmd}
                onPress={() => {
                  lastSubmittedApprovalIdRef.current = examinedApproval.actionId;
                  void cmd.submit("ResolveActionApproval", {
                    projectId: examinedApproval.projectId,
                    aggregateId: examinedApproval.actionId,
                    expectedRevision: examinedApproval.revision,
                    payload: {
                      action_id: examinedApproval.actionId,
                      approval_scope: examinedApproval.approvalScope ?? examinedApproval.scopeKey,
                      payload_digest: examinedApproval.payloadHash,
                      decision: "deny",
                      reason: approvalReason.trim(),
                    },
                  });
                }}
              >
                Refuser
              </Button>
            </div>
          </div>
        ) : null}
      </section>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Santé de la garde de sécurité">
          <div className="panel-header">
            <h4>Garde de sécurité</h4>
            <Button
              className="control-button"
              data-testid="structured-detail-open-guard"
              onPress={() => {
                setInspectGuardOpen(true);
              }}
            >
              Inspecter
            </Button>
          </div>
          <QueryStateView
            reading={guardRead}
            emptyCheck={() => false}
            emptyLabel="Aucune configuration de garde."
            onRetry={refresh}
          >
            {(guard) => (
              <>
                <dl className="space-kv-list">
                  <div>
                    <dt>Mode</dt>
                    <dd>{formatEnumLabel(guard.guardMode)}</dd>
                  </div>
                  {guard.guardMode !== "broker_only" ? (
                    <div>
                      <dt>Santé du service</dt>
                      <dd>
                        <span
                          className={
                            guard.healthStatus === "healthy"
                              ? "badge badge-success"
                              : "badge badge-attention"
                          }
                        >
                          {formatEnumLabel(guard.healthStatus)}
                        </span>
                      </dd>
                    </div>
                  ) : null}
                </dl>
                <details className="local-disclosure">
                  <summary>Détails techniques du garde</summary>
                  <dl className="space-kv-list">
                    <div>
                      <dt>Profil</dt>
                      <dd>{formatEnumLabel(guard.mappingProfile)}</dd>
                    </div>
                    <div>
                      <dt>Capacités</dt>
                      <dd className="mono">{guard.capabilities.join(", ") || "Aucune"}</dd>
                    </div>
                  </dl>
                </details>
              </>
            )}
          </QueryStateView>
        </section>

        <section className="space-subcard" aria-label="Mode d’isolation">
          <h4>Isolation</h4>
          <QueryStateView
            reading={policyRead}
            emptyCheck={() => false}
            emptyLabel="Aucune politique."
            onRetry={refresh}
          >
            {(policy) => (
              <dl className="space-kv-list">
                <div>
                  <dt>Mode d&apos;isolation actif</dt>
                  <dd>
                    <span
                      className={`badge ${
                        policy.effectiveIsolationMode === "strict"
                          ? "badge-success"
                          : policy.effectiveIsolationMode === "standard"
                            ? "badge-attention"
                            : "badge-unknown"
                      }`}
                    >
                      {policy.effectiveIsolationMode === "strict"
                        ? "Strict · confinement OS"
                        : policy.effectiveIsolationMode === "standard"
                          ? "Standard · code exécuté sans confinement sous le même compte OS"
                          : "non renseigné"}
                    </span>
                  </dd>
                </div>
                <div>
                  <dt>Suspensions / Révocations actives</dt>
                  <dd className="mono">
                    {String(policy.activeSuspensionsCount)} /{" "}
                    {String(policy.activeRevocationsCount)}
                  </dd>
                </div>
              </dl>
            )}
          </QueryStateView>
        </section>
      </div>

      <div className="space-form-grid">
        <SmartField
          label="Projet cible"
          value={activeProject ?? ""}
          options={projectsDir.projects.map((project) => ({
            value: project.id,
            label: project.name,
            keywords: [project.id],
          }))}
          disabled={policyScopeKind === "global"}
          onValueChange={(id) => {
            projectsDir.setSelectedProjectId(id || null);
          }}
        />
        <label className="space-field">
          <span>Portée de l’isolation</span>
          <select
            className="control-input"
            value={policyScopeKind}
            onChange={(event) => {
              const value = event.currentTarget.value;
              if (value === "project" || value === "global") {
                setPolicyScopeKind(value);
                setTargetIsolation(null);
              }
            }}
          >
            <option value="project">Projet sélectionné</option>
            <option value="global">Tous les projets</option>
          </select>
        </label>
        <label className="space-field">
          <span>Mode d&apos;isolation cible</span>
          <select
            className="control-input mono"
            value={targetIsolation}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (policyTarget && (v === "strict" || v === "standard")) {
                setTargetIsolation({ scope: policyTarget, mode: v });
              }
            }}
          >
            <option value="strict">Strict · confinement OS</option>
            <option value="standard">Standard</option>
          </select>
        </label>
      </div>

      <div className="space-actions space-mt-2">
        <Button
          className="control-button control-button-primary"
          isDisabled={!canSubmitPolicy}
          onPress={() => {
            if (!canSubmitPolicy) {
              return;
            }
            const policyState = policyRead.data;
            if (policyScopeKind === "global" && authorityGeneration) {
              void cmd.submit("SetPolicy", {
                projectId: null,
                aggregateId: authorityGeneration,
                expectedRevision: policyState.globalPolicyRevision ?? 0,
                payload: {
                  scope_kind: "global",
                  scope_id: "global",
                  isolation_mode: targetIsolation,
                  policy_version: "v1",
                  reason: `Application isolation ${targetIsolation}`,
                },
              });
            } else if (activeProject) {
              void cmd.submit("SetPolicy", {
                projectId: activeProject,
                aggregateId: activeProject,
                expectedRevision: policyState.projectPolicyRevision ?? 0,
                payload: {
                  scope_kind: "project",
                  scope_id: activeProject,
                  isolation_mode: targetIsolation,
                  policy_version: "v1",
                  reason: `Application isolation ${targetIsolation}`,
                },
              });
            }
          }}
        >
          Appliquer le mode {targetIsolation}
        </Button>
      </div>

      <details className="space-subcard local-disclosure space-mt-3">
        <summary>Configuration AI-Guard</summary>
        <div className="space-form-grid">
          <label className="space-field">
            <span>Mode AI-Guard</span>
            <select
              aria-label="Mode AI-Guard"
              className="control-input mono"
              value={effectiveGuardMode}
              onChange={(e) => {
                const nextMode = normalizeGuardMode(e.currentTarget.value);
                setGuardModeEdit(nextMode);
                if (nextMode !== "broker_only" && effectiveGuardTransport === "none") {
                  setGuardTransportEdit("https_tls");
                }
              }}
            >
              <option value="broker_only">Courtier seul</option>
              <option value="guard_optional">Guard facultatif · repli local</option>
              <option value="guard_required">Guard obligatoire</option>
            </select>
          </label>
          <label className="space-field">
            <span>Transport AI-Guard</span>
            <select
              aria-label="Transport AI-Guard"
              className="control-input"
              value={effectiveGuardMode === "broker_only" ? "none" : effectiveGuardTransport}
              disabled={effectiveGuardMode === "broker_only"}
              onChange={(e) => {
                setGuardTransportEdit(normalizeGuardTransport(e.currentTarget.value));
              }}
            >
              <option value="none">Aucun transport externe</option>
              <option value="https_tls">HTTPS chiffré (TLS)</option>
              <option value="https_mtls">HTTPS authentifié mutuellement (mTLS)</option>
              <option value="http">HTTP local uniquement</option>
            </select>
          </label>
          <label className="space-field">
            <span>Traitement des approbations AI-Guard</span>
            <select
              aria-label="Traitement des approbations AI-Guard"
              className="control-input mono"
              value={
                effectiveGuardMode === "broker_only"
                  ? "none_accepted"
                  : effectiveGuardMappingProfile
              }
              disabled={effectiveGuardMode === "broker_only"}
              onChange={(e) => {
                setGuardMappingEdit(normalizeGuardMappingProfile(e.currentTarget.value));
              }}
            >
              <option value="none_accepted">Aucun profil externe</option>
              <option value="unleash.guard_mapping.approval_v1">Approbation humaine v1</option>
            </select>
          </label>
          <label className="space-field">
            <span>Adresse AI-Guard</span>
            <input
              aria-label="Adresse AI-Guard"
              className="control-input mono"
              value={effectiveGuardEndpoint}
              placeholder="https://guard.local:8443 ou http://127.0.0.1:8080"
              disabled={effectiveGuardMode === "broker_only"}
              onChange={(e) => {
                setGuardEndpointEdit(e.currentTarget.value);
              }}
            />
          </label>
          <SmartField
            label="Référence secret AI-Guard"
            value={effectiveGuardSecretRef}
            options={[
              { value: "", label: "Aucune référence" },
              ...secretRefs.map((ref) => ({
                value: ref.refId,
                label: ref.purpose || ref.namespace,
                description: formatEnumLabel(ref.status),
                keywords: [ref.refId],
              })),
            ]}
            disabled={effectiveGuardMode === "broker_only"}
            onValueChange={setGuardSecretRefEdit}
          />
          {effectiveGuardMode === "guard_optional" ? (
            <SmartField
              label="Politique de repli AI-Guard"
              value={effectiveGuardFallback}
              options={[
                {
                  value: LOCAL_FALLBACK_POLICY,
                  label: "Repli local préautorisé",
                  keywords: [LOCAL_FALLBACK_POLICY],
                },
              ]}
              placeholder="Choisir le repli"
              onValueChange={setGuardFallbackEdit}
            />
          ) : null}
          <label className="space-field">
            <span>Motif configuration AI-Guard</span>
            <input
              aria-label="Motif configuration AI-Guard"
              className="control-input"
              value={guardConfigReason}
              onChange={(e) => {
                setGuardConfigReason(e.currentTarget.value);
              }}
            />
          </label>
        </div>
        <div className="space-actions space-mt-2">
          <Button
            className="control-button"
            isDisabled={!canSubmitGuardConfig}
            onPress={() => {
              if (
                !canSubmitGuardConfig ||
                !authorityGeneration ||
                !isValidUuid(authorityGeneration)
              ) {
                return;
              }
              const isBrokerOnly = effectiveGuardMode === "broker_only";
              void cmd.submit("ConfigureGuard", {
                projectId: null,
                aggregateId: authorityGeneration,
                expectedRevision: loadedGuardCfg?.revision ?? 0,
                payload: {
                  config: {
                    config_id: "default",
                    guard_mode: effectiveGuardMode,
                    endpoint:
                      isBrokerOnly || effectiveGuardEndpoint.trim().length === 0
                        ? null
                        : effectiveGuardEndpoint.trim(),
                    transport: isBrokerOnly ? "none" : effectiveGuardTransport,
                    secret_ref_id:
                      isBrokerOnly || effectiveGuardSecretRef.trim().length === 0
                        ? null
                        : effectiveGuardSecretRef.trim(),
                    evaluate_timeout_ms: 2000,
                    health_check_interval_s: 30,
                    decision_cache_max_age_s: 300,
                    fallback_policy_ref:
                      effectiveGuardMode === "guard_optional" &&
                      effectiveGuardFallback.trim().length > 0
                        ? effectiveGuardFallback.trim()
                        : null,
                    guard_mapping_profile: isBrokerOnly
                      ? "none_accepted"
                      : effectiveGuardMappingProfile,
                    reason: guardConfigReason.trim(),
                  },
                },
              });
            }}
          >
            Enregistrer la configuration de garde
          </Button>
          {effectiveGuardMode === "guard_optional" &&
          effectiveGuardFallback !== LOCAL_FALLBACK_POLICY ? (
            <AiLogicAssistButton
              transport={transport}
              projectId={activeProject}
              domain="guard"
              errorSummary="Le mode garde facultative nécessite une politique de repli local préautorisée."
              currentValue={`mode=${effectiveGuardMode}, fallback=${effectiveGuardFallback || "aucun"}`}
              compact
              onApplyProposal={() => {
                setGuardFallbackEdit(LOCAL_FALLBACK_POLICY);
              }}
            />
          ) : null}
        </div>
      </details>

      <StructuredDetailModal
        isOpen={inspectGuardOpen}
        onClose={() => {
          setInspectGuardOpen(false);
        }}
        title="Détail de la garde de sécurité"
        subtitle="État temps réel des protections, de l’isolation et des validations humaines."
        badges={[
          {
            label:
              guardRead.state === "ready"
                ? formatEnumLabel(guardRead.data.guardMode)
                : "Lecture en cours",
            tone: "info",
          },
          {
            label:
              approvals.length > 0
                ? `${String(approvals.length)} validations en attente`
                : "Aucune validation en attente",
            tone: approvals.length > 0 ? "attention" : "success",
          },
        ]}
        fields={[
          {
            label: "Mode de garde",
            value:
              guardRead.state === "ready" ? formatEnumLabel(guardRead.data.guardMode) : "Inconnu",
          },
          {
            label: "Santé",
            value:
              guardRead.state === "ready"
                ? formatEnumLabel(guardRead.data.healthStatus)
                : "Inconnue",
          },
          {
            label: "Isolation active",
            value:
              policySummary?.effectiveIsolationMode === "strict"
                ? "Strict · confinement système"
                : "Standard",
          },
          {
            label: "Suspensions actives",
            value: policySummary?.activeSuspensionsCount ?? 0,
          },
          {
            label: "Révocations actives",
            value: policySummary?.activeRevocationsCount ?? 0,
          },
        ]}
        rawData={{
          guard: guardRead.state === "ready" ? guardRead.data : null,
          policy: policySummary,
          pendingApprovalsCount: approvals.length,
        }}
      />

      <details className="space-subcard local-disclosure space-mt-3">
        <summary>Suspension d’un sujet</summary>
        <div className="space-form-grid">
          <label className="space-field">
            <span>Type de sujet</span>
            <select
              aria-label="Type de sujet à suspendre"
              className="control-input"
              value={subjectKind}
              disabled={readOnlySession || submittingCmd}
              onChange={(event) => {
                const v = event.currentTarget.value;
                if (
                  v === "agent" ||
                  v === "actor" ||
                  v === "provider_account" ||
                  v === "connector_account" ||
                  v === "skill" ||
                  v === "automation" ||
                  v === "client" ||
                  v === "workflow"
                ) {
                  setSubjectKind(v);
                }
              }}
            >
              <option value="agent">Agent</option>
              <option value="actor">Acteur</option>
              <option value="provider_account">Compte fournisseur IA</option>
              <option value="connector_account">Compte connecteur</option>
              <option value="skill">Compétence</option>
              <option value="automation">Automatisation</option>
              <option value="client">Client</option>
              <option value="workflow">Workflow</option>
            </select>
          </label>
          <label className="space-field">
            <span>Identifiant UUID du sujet</span>
            <input
              aria-label="Identifiant du sujet"
              className="control-input mono"
              value={subjectId}
              disabled={readOnlySession || submittingCmd}
              placeholder="00000000-0000-4000-8000-000000000000"
              onChange={(event) => {
                setSubjectId(event.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Motif de suspension</span>
            <input
              aria-label="Motif de suspension"
              className="control-input"
              value={suspendReason}
              disabled={readOnlySession || submittingCmd}
              onChange={(event) => {
                setSuspendReason(event.currentTarget.value);
              }}
            />
          </label>
        </div>
        <Button
          className="control-button space-mt-2"
          isPending={submittingCmd}
          isDisabled={
            readOnlySession || submittingCmd || !isValidUuid(subjectId) || !suspendReason.trim()
          }
          onPress={() => {
            if (readOnlySession || submittingCmd || !isValidUuid(subjectId)) return;
            // AUD-P5-UNLEASH-009 : transmettre `subject_kind` obligatoire + `expectedRevision: 0`
            // pour une nouvelle suspension (au lieu de 1 codé en dur sans subject_kind).
            void cmd.submit("SuspendSubject", {
              projectId: null,
              aggregateId: subjectId.trim(),
              expectedRevision: 0,
              payload: {
                subject_kind: subjectKind,
                subject_id: subjectId.trim(),
                scope_kind: "global",
                scope_id: "global",
                reason: suspendReason.trim(),
              },
            });
          }}
        >
          Suspendre le sujet
        </Button>
      </details>

      <CommandFeedbackBox
        state={cmd.state}
        testId="settings-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />
    </section>
  );
}
