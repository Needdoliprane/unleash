// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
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

type PolicySummaryView = {
  readonly effectiveIsolationMode: "standard" | "strict" | null;
  readonly globalPolicyRevision: number | null;
  readonly projectPolicyRevision: number | null;
  readonly activeSuspensionsCount: number;
  readonly activeRevocationsCount: number;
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

type SecretRefRow = {
  readonly refId: string;
  readonly aggregateId: string | null;
  readonly status: string;
  readonly revision: number;
};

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

function decodePolicySummary(value: unknown): PolicySummaryView {
  const rec = asRecord(value);
  const rawMode = readOptionalString(rec, "effective_isolation_mode");
  const effectiveIsolationMode = rawMode === "standard" || rawMode === "strict" ? rawMode : null;
  const globalPolicy = asOptionalRecord(rec.global_policy);
  const projectPolicy = asOptionalRecord(rec.project_policy);
  return {
    effectiveIsolationMode,
    globalPolicyRevision: globalPolicy ? readOptionalNumber(globalPolicy, "revision") : null,
    projectPolicyRevision: projectPolicy ? readOptionalNumber(projectPolicy, "revision") : null,
    activeSuspensionsCount: readNumber(rec, "active_suspensions_count", 0),
    activeRevocationsCount: readNumber(rec, "active_revocations_count", 0),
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

function decodeSecretRefs(value: unknown): SecretRefRow[] {
  return decodeRecordList(value, ["references", "items"]).map((rec, idx) => {
    const refId = readString(rec, "ref_id", `sec-${String(idx)}`);
    return {
      refId,
      aggregateId: isValidUuid(refId) ? refId : readOptionalString(rec, "secret_ref_id"),
      status: readString(rec, "status", "active"),
      revision: readNumber(rec, "revision", 1),
    };
  });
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
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const settingsReq = useMemo<GuiQueryInput>(
    () => ({ project_id: null, payload: { scope_kind: "user", scope_id: "default" } }),
    [],
  );

  const daemonRead = useIpcRead(transport, "GetDaemonStatus", emptyReq, decodeDaemonMeta, attempt);
  const projectsDir = useProjectDirectory(transport, null, attempt);
  const activeProject = projectsDir.selectedProjectId;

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

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, () => {
    refresh();
  });

  const authorityGeneration =
    daemonRead.state === "ready" ? daemonRead.data.authorityGeneration : null;
  const loadedSettings = settingsRead.state === "ready" ? settingsRead.data : null;
  const effectivePoolLimit = poolLimitInput ?? loadedSettings?.maxActiveExecutions ?? 5;
  const canSubmitPolicy =
    policyScopeKind === "global"
      ? Boolean(authorityGeneration && isValidUuid(authorityGeneration))
      : Boolean(activeProject && isValidUuid(activeProject));
  const canSubmitSettings = Boolean(
    authorityGeneration && isValidUuid(authorityGeneration) && loadedSettings,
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
                  <dd className="mono">{guard.guardMode}</dd>
                </div>
                <div>
                  <dt>État de santé</dt>
                  <dd>
                    <span
                      className={`badge ${
                        guard.healthStatus === "healthy" ? "badge-success" : "badge-attention"
                      }`}
                    >
                      {guard.healthStatus}
                    </span>
                  </dd>
                </div>
                <div>
                  <dt>Profil mapping</dt>
                  <dd className="mono">{guard.mappingProfile}</dd>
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
            <option value="project">project ({activeProject ?? "aucun projet"})</option>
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
  const [namespace, setNamespace] = useState("providers.openai");
  const [purpose, setPurpose] = useState("api_key");
  const [selectedRefId, setSelectedRefId] = useState<string | null>(null);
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
                <strong className="mono">{item.refId}</strong>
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
          <span>Namespace cible</span>
          <input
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
            className="control-input mono"
            value={purpose}
            onChange={(e) => {
              setPurpose(e.currentTarget.value);
            }}
          />
        </label>
      </div>

      <div className="space-actions space-mt-2">
        <Button
          className="control-button control-button-primary"
          onPress={() => {
            void cmd.submit("BeginSecretImport", {
              projectId: null,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: { namespace, purpose, target_kind: "native_os_prompt" },
            });
          }}
        >
          Ouvrir saisie native OS (BeginSecretImport)
        </Button>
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

function MaintenanceSection({ transport }: { transport: TransportAdapter }) {
  const [attempt, setAttempt] = useState(0);
  const [confirmPurgeHistory, setConfirmPurgeHistory] = useState(false);
  const [confirmStopDaemon, setConfirmStopDaemon] = useState(false);
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const statusRead = useIpcRead(transport, "GetDaemonStatus", emptyReq, decodeDaemonMeta, attempt);
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, () => {
    refresh();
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

export function SettingsSpace({ transport }: { transport: TransportAdapter }) {
  const headingId = useId();
  const [subView, setSubView] = useState<
    "profiles" | "guard_isolation" | "secrets" | "connectors" | "maintenance"
  >("profiles");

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
            { id: "maintenance", label: "Maintenance & Daemon" },
          ]}
        />
      </div>

      {subView === "profiles" ? <ProviderProfilesPanel transport={transport} /> : null}
      {subView === "guard_isolation" ? <GuardAndIsolationSection transport={transport} /> : null}
      {subView === "secrets" ? <NativeSecretsSection transport={transport} /> : null}
      {subView === "connectors" ? <ConnectorsSpace transport={transport} /> : null}
      {subView === "maintenance" ? <MaintenanceSection transport={transport} /> : null}
    </section>
  );
}
