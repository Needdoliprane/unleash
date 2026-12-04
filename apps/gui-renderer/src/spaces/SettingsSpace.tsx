// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import {
  readShortcutModePreference,
  readUiScalePreference,
  writeShortcutModePreference,
  writeUiScalePreference,
  type SpaceShortcutMode,
  type UiScalePercent,
} from "../ipc/uiPreferences";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { ConnectorsSpace } from "./ConnectorsSpace";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  SpaceSubNav,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  decodeSecretRefs,
  extractErrorDetails,
  formatEnumLabel,
  isValidUuid,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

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

type SettingsPoolView = {
  readonly revision: number;
  readonly maxActiveExecutions: number;
  readonly controlReserveMode: string;
  readonly controlReservedUnits: number;
  readonly controlBurstLimit: number;
  readonly checkpointEscalationS: number;
  readonly projectWeight: number;
  readonly retentionVersion: string;
  readonly modelPolicyVersionsCount: number;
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

function decodeSettings(value: unknown): SettingsPoolView {
  const rec = asRecord(value);
  const pool = asOptionalRecord(rec.execution_pool);
  const retention = asOptionalRecord(rec.retention_policy);
  const modelPolicies = Array.isArray(rec.model_policy_versions) ? rec.model_policy_versions : [];
  return {
    revision: readNumber(rec, "revision", 1),
    maxActiveExecutions: pool ? readNumber(pool, "max_active_executions", 5) : 5,
    controlReserveMode: pool ? readString(pool, "control_reserve_mode", "soft") : "soft",
    controlReservedUnits: pool ? readNumber(pool, "control_reserved_units", 1) : 1,
    controlBurstLimit: pool ? readNumber(pool, "control_burst_limit", 2) : 2,
    checkpointEscalationS: pool ? readNumber(pool, "checkpoint_escalation_s", 60) : 60,
    projectWeight: pool ? readNumber(pool, "project_weight", 1) : 1,
    retentionVersion: retention
      ? readString(retention, "policy_version", "unleash.retention.default.v1")
      : "unleash.retention.default.v1",
    modelPolicyVersionsCount: modelPolicies.length,
  };
}

function decodeDaemonMeta(value: unknown): {
  readonly authorityGeneration: string | null;
  readonly revision: number | null;
} {
  const rec = asRecord(value);
  return {
    authorityGeneration: readOptionalString(rec, "authority_generation"),
    revision: readOptionalNumber(rec, "revision"),
  };
}

function GuardAndIsolationSection({ transport }: { transport: TransportAdapter }) {
  const [attempt, setAttempt] = useState(0);
  const [poolLimitInput, setPoolLimitInput] = useState<number | null>(null);
  const [policyScopeKind, setPolicyScopeKind] = useState<"project" | "global">("project");
  const [targetIsolation, setTargetIsolation] = useState<"strict" | "standard">("strict");
  const [subjectId, setSubjectId] = useState("");
  const [examinedApprovalId, setExaminedApprovalId] = useState<string | null>(null);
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
  const settingsReq = useMemo<GuiQueryInput>(
    () => ({ project_id: null, payload: { scope_kind: "user", scope_id: "default" } }),
    [],
  );

  const daemonRead = useIpcRead(transport, "GetDaemonStatus", emptyReq, decodeDaemonMeta, attempt);
  const projectsDir = useProjectDirectory(transport, null, attempt);
  const activeProject = projectsDir.selectedProjectId;
  const activeProjectObj = projectsDir.selectedProject;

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
  const settingsRead = useIpcRead(transport, "ReadSettings", settingsReq, decodeSettings, attempt);
  const recoveryApprovalsRead = useIpcRead(
    transport,
    "InspectRecovery",
    emptyReq,
    decodePendingApprovals,
    attempt,
  );
  const secretRefsRead = useIpcRead(
    transport,
    "GetSecretReferenceStatus",
    emptyReq,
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
                  `Cette demande (${conflictedId}) a déjà été tranchée par un autre opérateur : état = ${stateLabel}${
                    disp ? ` (${formatEnumLabel(disp)})` : ""
                  }${dispReason ? ` · motif : ${dispReason}` : ""}.`,
                );
              } else {
                setApprovalResolutionNotice(
                  `Cette demande (${conflictedId}) a déjà été tranchée par un autre opérateur et retirée de la file.`,
                );
              }
            })
            .catch(() => {
              setApprovalResolutionNotice(
                `Cette demande (${conflictedId}) a déjà été tranchée par un autre opérateur ; la file a été rechargée.`,
              );
            });
        }
      }
    },
  );

  const authorityGeneration =
    daemonRead.state === "ready" ? daemonRead.data.authorityGeneration : null;
  const loadedSettings = settingsRead.state === "ready" ? settingsRead.data : null;
  const policySummary = policyRead.state === "ready" ? policyRead.data : null;
  const loadedGuardCfg = policySummary?.guardConfig ?? null;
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
  const effectivePoolLimit = poolLimitInput ?? loadedSettings?.maxActiveExecutions ?? 5;
  const canSubmitPolicy =
    policyScopeKind === "global"
      ? Boolean(authorityGeneration && isValidUuid(authorityGeneration))
      : Boolean(activeProject && isValidUuid(activeProject));
  const canSubmitSettings = Boolean(
    authorityGeneration && isValidUuid(authorityGeneration) && loadedSettings,
  );
  const canSubmitGuardConfig = Boolean(
    authorityGeneration && isValidUuid(authorityGeneration) && guardConfigReason.trim().length > 0,
  );

  return (
    <section className="panel-card space-panel" aria-label="Politiques, AI-Guard et Isolation">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Politiques de modèles, AI-Guard &amp; Isolation OS</h3>
          <p className="space-subtitle">
            <code>standard</code> reste non confiné pour le code exécuté sous le même UID ;{" "}
            <code>strict</code> active Seatbelt/bubblewrap et le proxy d&apos;egress.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser politiques et santé Guard
        </Button>
      </div>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Santé AI-Guard">
          <h4>AI-Guard (ReadGuardHealth)</h4>
          <QueryStateView
            reading={guardRead}
            emptyCheck={() => false}
            emptyLabel="Aucune configuration Guard."
            onRetry={refresh}
          >
            {(guard) => (
              <dl className="space-kv-list">
                <div>
                  <dt>Mode</dt>
                  <dd>{formatEnumLabel(guard.guardMode)}</dd>
                </div>
                <div>
                  <dt>État de santé</dt>
                  <dd>
                    <span
                      className={`badge ${
                        guard.healthStatus === "healthy" ? "badge-success" : "badge-attention"
                      }`}
                    >
                      {formatEnumLabel(guard.healthStatus)}
                    </span>
                  </dd>
                </div>
                <div>
                  <dt>Profil mapping</dt>
                  <dd>{formatEnumLabel(guard.mappingProfile)}</dd>
                </div>
                <div>
                  <dt>Capacités négociées</dt>
                  <dd className="mono">
                    {guard.capabilities.length > 0 ? guard.capabilities.join(", ") : "aucune"}
                  </dd>
                </div>
              </dl>
            )}
          </QueryStateView>
        </section>

        <section className="space-subcard" aria-label="Mode d'isolation et pool global">
          <h4>Isolation &amp; Pool global (5 / 50)</h4>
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
                        ? "strict (confinement OS Seatbelt/bubblewrap)"
                        : policy.effectiveIsolationMode === "standard"
                          ? "standard (non confiné — même UID OS)"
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

          <QueryStateView
            reading={settingsRead}
            emptyCheck={() => false}
            emptyLabel="Aucun réglage."
            onRetry={refresh}
          >
            {(settings) => (
              <p className="mono space-mt-2">
                Pool : {String(settings.maxActiveExecutions)}/50 · réserve{" "}
                {settings.controlReserveMode} ({String(settings.controlReservedUnits)}) · rétention{" "}
                {settings.retentionVersion} · {String(settings.modelPolicyVersionsCount)} politiques
                modèle (rev {String(settings.revision)})
              </p>
            )}
          </QueryStateView>
        </section>
      </div>

      <div className="space-form-grid">
        <label className="space-field">
          <span>Projet cible (politique et portée)</span>
          <select
            aria-label="Projet cible (politique et portée)"
            className="control-input mono"
            value={activeProject ?? ""}
            onChange={(e) => {
              projectsDir.setSelectedProjectId(e.currentTarget.value);
            }}
          >
            <option value="">— Choisir un projet —</option>
            {projectsDir.projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name} ({p.id})
              </option>
            ))}
          </select>
        </label>
        <label className="space-field">
          <span>Portée SetPolicy</span>
          <select
            className="control-input mono"
            value={policyScopeKind}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "project" || v === "global") {
                setPolicyScopeKind(v);
              }
            }}
          >
            <option value="project">
              project (
              {activeProjectObj
                ? `${activeProjectObj.name} (${activeProjectObj.id})`
                : (activeProject ?? "aucun projet")}
              )
            </option>
            <option value="global">global</option>
          </select>
        </label>
        <label className="space-field">
          <span>Mode d&apos;isolation cible</span>
          <select
            className="control-input mono"
            value={targetIsolation}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "strict" || v === "standard") {
                setTargetIsolation(v);
              }
            }}
          >
            <option value="strict">strict</option>
            <option value="standard">standard</option>
          </select>
        </label>
        <label className="space-field">
          <span>Plafond pool global (1..50)</span>
          <input
            type="number"
            min={1}
            max={50}
            className="control-input mono"
            value={effectivePoolLimit}
            onChange={(e) => {
              setPoolLimitInput(Math.max(1, Math.min(50, Number(e.currentTarget.value) || 5)));
            }}
          />
        </label>
        <label className="space-field">
          <span>Sujet / action ciblé (UUID, Guard)</span>
          <input
            className="control-input mono"
            value={subjectId}
            placeholder="UUID sujet ou action Guard…"
            onChange={(e) => {
              setSubjectId(e.currentTarget.value);
            }}
          />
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
            const policyState = policyRead.state === "ready" ? policyRead.data : null;
            if (policyScopeKind === "global" && authorityGeneration) {
              void cmd.submit("SetPolicy", {
                projectId: null,
                aggregateId: authorityGeneration,
                expectedRevision: policyState?.globalPolicyRevision ?? 0,
                payload: {
                  scope_kind: "global",
                  scope_id: "global",
                  isolation_mode: targetIsolation,
                  policy_version: "v1",
                  reason: `Application isolation ${targetIsolation} Q-05`,
                },
              });
            } else if (activeProject) {
              void cmd.submit("SetPolicy", {
                projectId: activeProject,
                aggregateId: activeProject,
                expectedRevision: policyState?.projectPolicyRevision ?? 0,
                payload: {
                  scope_kind: "project",
                  scope_id: activeProject,
                  isolation_mode: targetIsolation,
                  policy_version: "v1",
                  reason: `Application isolation ${targetIsolation} Q-05`,
                },
              });
            }
          }}
        >
          Appliquer isolation {targetIsolation} (SetPolicy)
        </Button>
        <Button
          className="control-button"
          isDisabled={!canSubmitSettings}
          onPress={() => {
            if (!authorityGeneration || !loadedSettings) {
              return;
            }
            void cmd.submit("SetSettings", {
              projectId: null,
              aggregateId: authorityGeneration,
              expectedRevision: loadedSettings.revision,
              payload: {
                scope_kind: "user",
                scope_id: "default",
                patch: {
                  execution_pool: {
                    max_active_executions: effectivePoolLimit,
                    control_reserve_mode: loadedSettings.controlReserveMode,
                    control_reserved_units: loadedSettings.controlReservedUnits,
                    control_burst_limit: loadedSettings.controlBurstLimit,
                    checkpoint_escalation_s: loadedSettings.checkpointEscalationS,
                    project_weight: loadedSettings.projectWeight,
                  },
                },
              },
            });
          }}
        >
          Enregistrer limite pool (SetSettings)
        </Button>
        <Button
          className="control-button"
          isDisabled={!isValidUuid(subjectId)}
          onPress={() => {
            if (!isValidUuid(subjectId)) {
              return;
            }
            void cmd.submit("SuspendSubject", {
              projectId: null,
              aggregateId: subjectId.trim(),
              expectedRevision: 1,
              payload: { reason: "Suspension préventive" },
            });
          }}
        >
          Suspendre sujet
        </Button>
      </div>

      <section className="space-subcard space-mt-3" aria-label="Configuration AI-Guard">
        <h4>Configuration AI-Guard (ConfigureGuard)</h4>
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
              <option value="broker_only">broker_only (sans endpoint externe)</option>
              <option value="guard_optional">guard_optional (repli local exigé)</option>
              <option value="guard_required">guard_required (endpoint obligatoire)</option>
            </select>
          </label>
          <label className="space-field">
            <span>Transport AI-Guard</span>
            <select
              aria-label="Transport AI-Guard"
              className="control-input mono"
              value={effectiveGuardMode === "broker_only" ? "none" : effectiveGuardTransport}
              disabled={effectiveGuardMode === "broker_only"}
              onChange={(e) => {
                setGuardTransportEdit(normalizeGuardTransport(e.currentTarget.value));
              }}
            >
              <option value="none">none</option>
              <option value="https_tls">https_tls</option>
              <option value="https_mtls">https_mtls</option>
              <option value="http">http</option>
            </select>
          </label>
          <label className="space-field">
            <span>Profil mapping AI-Guard</span>
            <select
              aria-label="Profil mapping AI-Guard"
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
              <option value="none_accepted">none_accepted</option>
              <option value="unleash.guard_mapping.approval_v1">
                unleash.guard_mapping.approval_v1
              </option>
            </select>
          </label>
          <label className="space-field">
            <span>Endpoint AI-Guard</span>
            <input
              aria-label="Endpoint AI-Guard"
              className="control-input mono"
              value={effectiveGuardEndpoint}
              placeholder="https://guard.local:8443 ou http://127.0.0.1:8080"
              disabled={effectiveGuardMode === "broker_only"}
              onChange={(e) => {
                setGuardEndpointEdit(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Référence secret AI-Guard</span>
            <select
              aria-label="Référence secret AI-Guard"
              className="control-input mono"
              value={effectiveGuardSecretRef}
              disabled={effectiveGuardMode === "broker_only"}
              onChange={(e) => {
                setGuardSecretRefEdit(e.currentTarget.value);
              }}
            >
              <option value="">— Aucune référence —</option>
              {secretRefs.map((ref) => (
                <option key={ref.refId} value={ref.refId}>
                  {ref.refId} ({ref.status})
                </option>
              ))}
            </select>
          </label>
          {effectiveGuardMode === "guard_optional" ? (
            <label className="space-field">
              <span>Politique de repli AI-Guard</span>
              <input
                aria-label="Politique de repli AI-Guard"
                className="control-input mono"
                value={effectiveGuardFallback}
                placeholder="ex : policy.local.fallback.v1"
                onChange={(e) => {
                  setGuardFallbackEdit(e.currentTarget.value);
                }}
              />
            </label>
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
              if (!authorityGeneration || !isValidUuid(authorityGeneration)) {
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
            Configurer AI-Guard (ConfigureGuard)
          </Button>
        </div>
      </section>

      <section className="space-subcard space-mt-3" aria-label="File d'approbations">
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
                const targetLabel = projMatch
                  ? `${projMatch.name} (${projMatch.id})`
                  : (item.projectId ?? item.actionId);
                const requestedAtLabel = item.requestedAtMs
                  ? new Date(item.requestedAtMs).toLocaleString("fr-FR")
                  : null;
                const expiresAtLabel = item.expiresAtMs
                  ? new Date(item.expiresAtMs).toLocaleString("fr-FR")
                  : null;
                return (
                  <li
                    key={item.actionId}
                    className="space-list-row"
                    data-selected={examinedApproval?.actionId === item.actionId}
                  >
                    <div>
                      <strong>
                        Action : {formatEnumLabel(item.classification)} · Cible : {targetLabel}
                      </strong>
                      <div className="space-muted">
                        Raison : {item.reason} · Conséquence : {item.approvalScope ?? item.scopeKey}{" "}
                        · Statut : {formatEnumLabel(item.state)}
                        {item.commandSummary ? ` · Commande : ${item.commandSummary}` : ""}
                        {requestedAtLabel ? ` · Demandée : ${requestedAtLabel}` : ""}
                        {expiresAtLabel ? ` · Échéance : ${expiresAtLabel}` : ""}
                      </div>
                    </div>
                    <Button
                      className="control-button"
                      aria-expanded={examinedApproval?.actionId === item.actionId}
                      onPress={() => {
                        setExaminedApprovalId((prev) =>
                          prev === item.actionId ? null : item.actionId,
                        );
                        setApprovalReason("");
                      }}
                    >
                      Examiner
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
                <dt>Action</dt>
                <dd className="mono">{examinedApproval.actionId}</dd>
              </div>
              {examinedApproval.commandSummary ? (
                <div>
                  <dt>Opération demandée</dt>
                  <dd className="mono">{examinedApproval.commandSummary}</dd>
                </div>
              ) : null}
              <div>
                <dt>Périmètre (approval_scope)</dt>
                <dd className="mono">
                  {examinedApproval.approvalScope ?? examinedApproval.scopeKey}
                </dd>
              </div>
              <div>
                <dt>Empreinte (payload_digest)</dt>
                <dd className="mono">{examinedApproval.payloadHash}</dd>
              </div>
              <div>
                <dt>Révision</dt>
                <dd className="mono">{String(examinedApproval.revision)}</dd>
              </div>
            </dl>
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
                isDisabled={!approvalReason.trim()}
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
                isDisabled={!approvalReason.trim()}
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

function NativeSecretsSection({ transport }: { transport: TransportAdapter }) {
  const [attempt, setAttempt] = useState(0);
  const [targetPreset, setTargetPreset] = useState<"native_os_prompt" | "connector">(
    "native_os_prompt",
  );
  const [namespace, setNamespace] = useState("providers.openai");
  const [purpose, setPurpose] = useState("api_key");
  const [connectorTargetId, setConnectorTargetId] = useState(() => newUuid());
  const [selectedRefId, setSelectedRefId] = useState<string | null>(null);
  const [nativeImportInFlight, setNativeImportInFlight] = useState(false);
  const [nativeSecretStatus, setNativeSecretStatus] = useState<{
    readonly kind: "pending" | "completed" | "error";
    readonly message: string;
  } | null>(null);
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const secretRefsRead = useIpcRead(
    transport,
    "GetSecretReferenceStatus",
    emptyReq,
    decodeSecretRefs,
    attempt,
  );
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, () => {
    refresh();
  });

  const refs = useMemo(
    () => (secretRefsRead.state === "ready" ? secretRefsRead.data : []),
    [secretRefsRead],
  );
  const selectedRef = useMemo(() => {
    if (selectedRefId) {
      const found = refs.find((r) => r.refId === selectedRefId);
      if (found) {
        return found;
      }
    }
    return refs[0] ?? null;
  }, [refs, selectedRefId]);

  const revocableUuid = selectedRef?.aggregateId ?? null;
  const connectorTargetValid =
    targetPreset !== "connector" || isValidUuid(connectorTargetId.trim());

  return (
    <section className="panel-card space-panel" aria-label="Import natif de secrets OS">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Coffre &amp; Secrets natifs (aucune saisie dans le DOM)</h3>
          <p className="space-subtitle">
            Aucun champ secret HTML n&apos;existe dans la WebView. Le bouton ci-dessous ouvre la
            fenêtre native masquée OS (<code>unleash-platform</code>) via{" "}
            <code>BeginSecretImport</code> et ne restitue que la référence opaque.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser références
        </Button>
      </div>

      <QueryStateView
        reading={secretRefsRead}
        emptyCheck={(items) => items.length === 0}
        emptyLabel="Aucune référence de secret enregistrée."
        onRetry={refresh}
      >
        {(items) => (
          <ul className="space-list">
            {items.map((item) => (
              <li
                key={item.refId}
                className="space-list-row"
                data-selected={selectedRef?.refId === item.refId}
              >
                <div>
                  <strong className="mono">{item.refId}</strong>
                  <div className="mono space-muted">
                    {item.namespace}
                    {item.purpose ? ` · ${item.purpose}` : ""}
                    {item.targetKind ? ` · ${item.targetKind}` : ""}
                    {item.targetId ? ` · cible=${item.targetId}` : ""}
                  </div>
                </div>
                <div className="header-meta">
                  <span className="badge badge-success">{item.status}</span>
                  <Button
                    className="control-button"
                    aria-pressed={selectedRef?.refId === item.refId}
                    onPress={() => {
                      setSelectedRefId(item.refId);
                    }}
                  >
                    Cibler
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </QueryStateView>

      <div className="space-inline-form">
        <label className="space-field">
          <span>Cible import secret</span>
          <select
            aria-label="Cible import secret"
            className="control-input mono"
            value={targetPreset}
            onChange={(e) => {
              const next = e.currentTarget.value;
              if (next === "connector") {
                setTargetPreset("connector");
                setNamespace("connectors");
                setPurpose("connector_auth");
              } else {
                setTargetPreset("native_os_prompt");
                setNamespace("providers.openai");
                setPurpose("api_key");
              }
            }}
          >
            <option value="native_os_prompt">Général / Fournisseur (native_os_prompt)</option>
            <option value="connector">Connecteur Notion (connector_auth · target_id)</option>
          </select>
        </label>
        <label className="space-field">
          <span>Namespace cible</span>
          <input
            aria-label="Namespace cible"
            className="control-input mono"
            value={namespace}
            onChange={(e) => {
              setNamespace(e.currentTarget.value);
            }}
          />
        </label>
        <label className="space-field">
          <span>Usage (purpose)</span>
          <input
            aria-label="Usage (purpose)"
            className="control-input mono"
            value={purpose}
            onChange={(e) => {
              setPurpose(e.currentTarget.value);
            }}
          />
        </label>
        {targetPreset === "connector" ? (
          <label className="space-field">
            <span>Compte connecteur cible (target_id UUID)</span>
            <input
              aria-label="Compte connecteur cible (target_id UUID)"
              className="control-input mono"
              value={connectorTargetId}
              onChange={(e) => {
                setConnectorTargetId(e.currentTarget.value);
              }}
            />
          </label>
        ) : null}
      </div>

      <div className="space-actions space-mt-2">
        <Button
          className="control-button control-button-primary"
          isDisabled={!connectorTargetValid || nativeImportInFlight}
          onPress={() => {
            if (!connectorTargetValid || nativeImportInFlight) {
              return;
            }
            const cleanTargetId = connectorTargetId.trim();
            const isConnector = targetPreset === "connector";
            const importSessionId = isConnector ? cleanTargetId : newUuid();
            const cleanNamespace =
              namespace.trim() || (isConnector ? "connectors" : "providers.openai");
            const cleanPurpose = purpose.trim() || (isConnector ? "connector_auth" : "api_key");
            const resolvedTargetKind = isConnector ? "connector" : "native_os_prompt";
            const resolvedTargetId = isConnector ? cleanTargetId : importSessionId;
            // Identifiant unique lié côté hôte Rust par `extract_begin_secret_import_meta`
            const boundSecretRefId = resolvedTargetId;

            setNativeImportInFlight(true);
            setNativeSecretStatus({
              kind: "pending",
              message: "Ouverture de la session d'import sécurisée hors WebView…",
            });

            void (async () => {
              try {
                const beginReceipt = await cmd.submitReceipt("BeginSecretImport", {
                  projectId: null,
                  aggregateId: importSessionId,
                  expectedRevision: 0,
                  payload: isConnector
                    ? {
                        namespace: cleanNamespace,
                        purpose: cleanPurpose,
                        secret_kind: "bearer_token",
                        target_kind: "connector",
                        target_id: cleanTargetId,
                      }
                    : {
                        namespace: cleanNamespace,
                        purpose: cleanPurpose,
                        target_kind: "native_os_prompt",
                      },
                });
                if (!beginReceipt) {
                  setNativeSecretStatus({
                    kind: "error",
                    message:
                      "La session d'import de secret n'a pas pu être initialisée auprès du daemon.",
                  });
                  return;
                }

                if (!transport.completeNativeSecretImport) {
                  setNativeSecretStatus({
                    kind: "pending",
                    message:
                      "Session d'import ouverte en attente de capture native OS : aucun secret n'a encore été saisi dans cette vue.",
                  });
                  return;
                }

                setNativeSecretStatus({
                  kind: "pending",
                  message:
                    "Session ouverte — attente de saisie masquée hors WebView (fenêtre native OS)…",
                });

                const outcome = await transport.completeNativeSecretImport({
                  import_session_id: importSessionId,
                  secret_ref_id: boundSecretRefId,
                  prompt_label: `${cleanNamespace} (${cleanPurpose})`,
                  purpose: cleanPurpose,
                  max_bytes: null,
                });

                if (outcome.state !== "completed") {
                  const stateMessage =
                    outcome.state === "cancelled"
                      ? "Import annulé par l'opérateur : aucun secret enregistré."
                      : outcome.state === "no_interactive_channel"
                        ? "Aucun canal interactif OS disponible pour la saisie masquée (aucun repli WebView autorisé). Utilisez la CLI unleash pour importer ce secret."
                        : outcome.state === "empty_rejected"
                          ? "Entrée vide rejetée : aucun secret enregistré."
                          : "Secret trop volumineux (> 64 Kio) : rejeté et zéroïsé.";
                  setNativeSecretStatus({
                    kind: "error",
                    message: stateMessage,
                  });
                  return;
                }

                const opaqueRef = outcome.secret_ref_id.startsWith("os-secret:")
                  ? outcome.secret_ref_id
                  : `os-secret:${outcome.secret_ref_id}`;
                const bindReceipt = await cmd.submitReceipt("SetSecretReference", {
                  projectId: null,
                  aggregateId: boundSecretRefId,
                  expectedRevision: 0,
                  payload: {
                    secret_ref_id: boundSecretRefId,
                    opaque_secret_ref: opaqueRef,
                    target_kind: resolvedTargetKind,
                    target_id: resolvedTargetId,
                    reason: "Capture native OS hors WebView confirmée",
                  },
                });
                if (bindReceipt) {
                  setNativeSecretStatus({
                    kind: "completed",
                    message: `Référence opaque enregistrée (${boundSecretRefId}) — secret protégé dans le coffre OS.`,
                  });
                } else {
                  setNativeSecretStatus({
                    kind: "error",
                    message:
                      "Secret capturé côté OS mais échec d'enregistrement de la référence côté daemon.",
                  });
                }
              } catch (err) {
                setNativeSecretStatus({
                  kind: "error",
                  message: `Import natif interrompu : ${extractErrorDetails(err).message}`,
                });
              } finally {
                setNativeImportInFlight(false);
              }
            })();
          }}
        >
          Ouvrir saisie native OS (BeginSecretImport)
        </Button>
        {targetPreset === "connector" ? (
          <Button
            className="control-button"
            onPress={() => {
              setConnectorTargetId(newUuid());
            }}
          >
            Régénérer UUID cible
          </Button>
        ) : null}
        <Button
          className="control-button"
          isDisabled={!revocableUuid || !selectedRef}
          onPress={() => {
            if (!revocableUuid || !selectedRef) {
              return;
            }
            void cmd.submit("RevokeSecretReference", {
              projectId: null,
              aggregateId: revocableUuid,
              expectedRevision: selectedRef.revision,
              payload: { secret_ref_id: selectedRef.refId, revocation: "local_only" },
            });
          }}
        >
          Révoquer référence locale
        </Button>
      </div>

      {nativeSecretStatus ? (
        <div
          className={
            nativeSecretStatus.kind === "error"
              ? "space-error-box space-mt-2"
              : nativeSecretStatus.kind === "completed"
                ? "space-receipt-card space-mt-2"
                : "space-warning-box space-mt-2"
          }
          role={nativeSecretStatus.kind === "error" ? "alert" : "status"}
          data-testid="native-secret-status"
        >
          <span>{nativeSecretStatus.message}</span>
        </div>
      ) : null}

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

function AccessibilityAndDisplaySection() {
  const [shortcutMode, setShortcutMode] = useState<SpaceShortcutMode>(() =>
    readShortcutModePreference(),
  );
  const [uiScale, setUiScale] = useState<UiScalePercent>(() => readUiScalePreference());

  return (
    <section
      className="panel-card space-panel"
      aria-label="Accessibilité, taille du texte et raccourcis"
    >
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Accessibilité, Taille du texte (200 %) &amp; Raccourcis</h3>
          <p className="space-subtitle">
            Réglez l&apos;échelle du texte jusqu&apos;à 200 % (WCAG 1.4.4) et le mode des raccourcis
            numériques d&apos;espaces sans conflit avec les lecteurs d&apos;écran (WCAG 2.1.4).
          </p>
        </div>
      </div>

      <div className="space-form-grid">
        <label className="space-field">
          <span>Taille du texte de l&apos;interface</span>
          <select
            aria-label="Taille du texte de l'interface"
            className="control-input"
            value={String(uiScale)}
            onChange={(e) => {
              const parsed = Number(e.currentTarget.value);
              if (parsed === 100 || parsed === 125 || parsed === 150 || parsed === 200) {
                setUiScale(parsed);
                writeUiScalePreference(parsed);
              }
            }}
          >
            <option value="100">100 % (taille par défaut)</option>
            <option value="125">125 %</option>
            <option value="150">150 %</option>
            <option value="200">200 % (grand texte WCAG)</option>
          </select>
        </label>

        <label className="space-field">
          <span>Raccourcis clavier des espaces (1..0)</span>
          <select
            aria-label="Raccourcis clavier des espaces"
            className="control-input"
            value={shortcutMode}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "single_key" || v === "alt_modifier" || v === "disabled") {
                setShortcutMode(v);
                writeShortcutModePreference(v);
              }
            }}
          >
            <option value="single_key">Touches 1..0 directes (aligné TUI)</option>
            <option value="alt_modifier">Alt + touche 1..0 uniquement (modificateur)</option>
            <option value="disabled">Désactivés</option>
          </select>
        </label>
      </div>
    </section>
  );
}

function MaintenanceSection({
  transport,
  onMutation,
}: {
  transport: TransportAdapter;
  onMutation?: (() => void) | undefined;
}) {
  const [attempt, setAttempt] = useState(0);
  const [confirmPurgeHistory, setConfirmPurgeHistory] = useState(false);
  const [confirmStopDaemon, setConfirmStopDaemon] = useState(false);
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const statusRead = useIpcRead(transport, "GetDaemonStatus", emptyReq, decodeDaemonMeta, attempt);
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (op) => {
    refresh();
    if (op === "StopDaemon") {
      onMutation?.();
    }
  });

  const generation = statusRead.state === "ready" ? statusRead.data.authorityGeneration : null;
  const daemonRev = statusRead.state === "ready" ? statusRead.data.revision : null;
  const canStopDaemon = Boolean(
    generation && isValidUuid(generation) && daemonRev !== null && confirmStopDaemon,
  );

  return (
    <section className="panel-card space-panel" aria-label="Maintenance, rétention et daemon">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Maintenance, Rétention &amp; Cycle de vie Daemon</h3>
          <p className="space-subtitle">
            Politique <code>unleash.retention.default.v1</code>, reconstruction d&apos;index, purge
            et arrêt explicite <code>StopDaemon</code> ciblant la lignée active.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Relire état daemon
        </Button>
      </div>

      <div className="space-actions">
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("RebuildIndex", {
              projectId: null,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { scope: "all" },
            });
          }}
        >
          Reconstruire index (RebuildIndex)
        </Button>
      </div>

      <div className="space-warning-box space-mt-3">
        <label className="space-checkbox">
          <input
            type="checkbox"
            checked={confirmPurgeHistory}
            onChange={(e) => {
              setConfirmPurgeHistory(e.currentTarget.checked);
            }}
          />
          <span>
            Confirmer la purge irréversible sous politique <code>unleash.retention.default.v1</code>{" "}
            (PurgeHistory)
          </span>
        </label>
        <Button
          className="control-button"
          isDisabled={!confirmPurgeHistory}
          onPress={() => {
            if (!confirmPurgeHistory) {
              return;
            }
            void cmd.submit("PurgeHistory", {
              projectId: null,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: {
                scope_kind: "user",
                scope_id: "default",
                reason: "Purge manuelle sous politique unleash.retention.default.v1",
              },
            });
          }}
        >
          Purger historique (PurgeHistory)
        </Button>
      </div>

      <div className="space-warning-box space-mt-3">
        <label className="space-checkbox">
          <input
            type="checkbox"
            checked={confirmStopDaemon}
            onChange={(e) => {
              setConfirmStopDaemon(e.currentTarget.checked);
            }}
          />
          <span>Confirmer l&apos;arrêt contrôlé du daemon local (StopDaemon)</span>
        </label>
        <Button
          className="control-button"
          isDisabled={!canStopDaemon}
          onPress={() => {
            if (!generation || daemonRev === null) {
              return;
            }
            void cmd.submit("StopDaemon", {
              projectId: null,
              aggregateId: generation,
              expectedRevision: daemonRev,
              payload: {
                reason: "Arrêt explicite demandé depuis Settings",
                drain_timeout_ms: 5000,
              },
            });
          }}
        >
          Drainer &amp; arrêter daemon (StopDaemon)
        </Button>
      </div>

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

      <ParityOperationDrawer
        spaceId="settings"
        transport={transport}
        defaultAggregateId={generation}
      />
    </section>
  );
}

export function SettingsSpace({
  transport,
  initialSubView = "profiles",
  onMutation,
}: {
  transport: TransportAdapter;
  initialSubView?:
    "profiles" | "guard_isolation" | "secrets" | "connectors" | "accessibility" | "maintenance";
  onMutation?: () => void;
}) {
  const headingId = useId();
  const [subView, setSubView] = useState<
    "profiles" | "guard_isolation" | "secrets" | "connectors" | "accessibility" | "maintenance"
  >(initialSubView);

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <div className="panel-card space-subnav-bar">
        <h2 id={headingId} className="sr-only">
          Espace Paramètres et Maintenance
        </h2>
        <SpaceSubNav
          label="Sections des paramètres"
          activeId={subView}
          onChange={(id) => {
            if (
              id === "profiles" ||
              id === "guard_isolation" ||
              id === "secrets" ||
              id === "connectors" ||
              id === "accessibility" ||
              id === "maintenance"
            ) {
              setSubView(id);
            }
          }}
          items={[
            { id: "profiles", label: "Profils de modèles" },
            { id: "guard_isolation", label: "AI-Guard & Isolation" },
            { id: "secrets", label: "Secrets natifs (OS)" },
            { id: "connectors", label: "Connecteurs (OAuth PKCE)" },
            { id: "accessibility", label: "Affichage & Raccourcis" },
            { id: "maintenance", label: "Maintenance & Daemon" },
          ]}
        />
      </div>

      {subView === "profiles" ? <ProviderProfilesPanel transport={transport} /> : null}
      {subView === "guard_isolation" ? <GuardAndIsolationSection transport={transport} /> : null}
      {subView === "secrets" ? <NativeSecretsSection transport={transport} /> : null}
      {subView === "connectors" ? <ConnectorsSpace transport={transport} /> : null}
      {subView === "accessibility" ? <AccessibilityAndDisplaySection /> : null}
      {subView === "maintenance" ? (
        <MaintenanceSection transport={transport} onMutation={onMutation} />
      ) : null}
    </section>
  );
}
