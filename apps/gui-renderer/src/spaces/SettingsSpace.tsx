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
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  SpaceSubNav,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type GuardHealthSummary = {
  readonly guardMode: string;
  readonly healthStatus: string;
  readonly mappingProfile: string;
  readonly capabilities: string[];
};

type PolicySummaryView = {
  readonly isolationMode: string;
  readonly policyVersionsCount: number;
};

type SettingsPoolView = {
  readonly maxActiveExecutions: number;
  readonly controlReserveMode: string;
  readonly controlReservedUnits: number;
  readonly retentionVersion: string;
};

type SecretRefRow = {
  readonly refId: string;
  readonly status: string;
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
  const versions = Array.isArray(rec.model_policy_versions) ? rec.model_policy_versions : [];
  return {
    isolationMode: readString(rec, "isolation_mode", "standard"),
    policyVersionsCount: versions.length,
  };
}

function decodeSettings(value: unknown): SettingsPoolView {
  const rec = asRecord(value);
  const pool = asOptionalRecord(rec.execution_pool);
  const retention = asOptionalRecord(rec.retention_policy);
  return {
    maxActiveExecutions: pool ? readNumber(pool, "max_active_executions", 5) : 5,
    controlReserveMode: pool ? readString(pool, "control_reserve_mode", "soft") : "soft",
    controlReservedUnits: pool ? readNumber(pool, "control_reserved_units", 1) : 1,
    retentionVersion: retention
      ? readString(retention, "policy_version", "unleash.retention.default.v1")
      : "unleash.retention.default.v1",
  };
}

function decodeSecretRefs(value: unknown): SecretRefRow[] {
  return decodeRecordList(value, ["references", "items"]).map((rec, idx) => ({
    refId: readString(rec, "ref_id", `sec-${String(idx)}`),
    status: readString(rec, "status", "configured"),
  }));
}

function GuardAndIsolationSection({ transport }: { transport: TransportAdapter }) {
  const [attempt, setAttempt] = useState(0);
  const [poolLimit, setPoolLimit] = useState(5);
  const [subjectId, setSubjectId] = useState(DEFAULT_AGGREGATE_UUID);
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const settingsReq = useMemo<GuiQueryInput>(
    () => ({ project_id: null, payload: { scope_kind: "user", scope_id: "default" } }),
    [],
  );

  const guardRead = useIpcRead(transport, "ReadGuardHealth", emptyReq, decodeGuardHealth, attempt);
  const policyRead = useIpcRead(
    transport,
    "ReadPolicySummary",
    emptyReq,
    decodePolicySummary,
    attempt,
  );
  const settingsRead = useIpcRead(transport, "ReadSettings", settingsReq, decodeSettings, attempt);

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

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
                        policy.isolationMode === "strict" ? "badge-success" : "badge-attention"
                      }`}
                    >
                      {policy.isolationMode === "strict"
                        ? "strict (confinement OS Seatbelt/bubblewrap)"
                        : "standard (non confiné — même UID OS)"}
                    </span>
                  </dd>
                </div>
                <div>
                  <dt>Versions politique modèle</dt>
                  <dd className="mono">{String(policy.policyVersionsCount)}</dd>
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
              <p className="mono" style={{ marginTop: "8px" }}>
                Pool : {String(settings.maxActiveExecutions)}/50 · réserve{" "}
                {settings.controlReserveMode} ({String(settings.controlReservedUnits)}) · rétention{" "}
                {settings.retentionVersion}
              </p>
            )}
          </QueryStateView>
        </section>
      </div>

      <div className="space-inline-form" style={{ marginTop: "12px" }}>
        <label className="space-field">
          <span>Plafond pool global (1..50)</span>
          <input
            type="number"
            min={1}
            max={50}
            className="control-input mono"
            value={poolLimit}
            onChange={(e) => {
              setPoolLimit(Number(e.currentTarget.value) || 5);
            }}
          />
        </label>
        <label className="space-field">
          <span>Sujet ciblé (Guard)</span>
          <input
            className="control-input mono"
            value={subjectId}
            onChange={(e) => {
              setSubjectId(e.currentTarget.value);
            }}
          />
        </label>
      </div>

      <div className="space-actions" style={{ marginTop: "8px" }}>
        <Button
          className="control-button control-button-primary"
          onPress={() => {
            void cmd.submit("SetPolicy", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: DEFAULT_PROJECT_UUID,
              expectedRevision: 1,
              payload: {
                scope_kind: "project",
                scope_id: DEFAULT_PROJECT_UUID,
                isolation_mode: "strict",
                policy_version: "v1",
                reason: "Activation confinement strict Q-05",
              },
            });
          }}
        >
          Appliquer isolation strict (SetPolicy)
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("SetSettings", {
              projectId: null,
              aggregateId: DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: {
                scope_kind: "user",
                scope_id: "default",
                patch: { execution_pool: { max_active_executions: poolLimit } },
              },
            });
          }}
        >
          Enregistrer limite pool (SetSettings)
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("SuspendSubject", {
              projectId: null,
              aggregateId: subjectId,
              expectedRevision: 1,
              payload: { reason: "Suspension préventive" },
            });
          }}
        >
          Suspendre sujet
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("ResolveActionApproval", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: subjectId,
              expectedRevision: 1,
              payload: { decision: "approve", reason: "Approbation humaine explicite" },
            });
          }}
        >
          Approuver action Guard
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
  const cmd = useSpaceCommand(transport, refresh);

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
        {(refs) => (
          <ul className="space-list">
            {refs.map((item) => (
              <li key={item.refId} className="space-list-row">
                <strong className="mono">{item.refId}</strong>
                <span className="badge badge-success">{item.status}</span>
              </li>
            ))}
          </ul>
        )}
      </QueryStateView>

      <div className="space-inline-form" style={{ marginTop: "12px" }}>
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

      <div className="space-actions" style={{ marginTop: "8px" }}>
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
          onPress={() => {
            void cmd.submit("RevokeSecretReference", {
              projectId: null,
              aggregateId: DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: { namespace, revocation: "local_only" },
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
  const emptyReq = useMemo<GuiQueryInput>(() => ({ project_id: null, payload: {} }), []);
  const statusRead = useIpcRead(
    transport,
    "GetDaemonStatus",
    emptyReq,
    (v) => asRecord(v),
    attempt,
  );
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  const generation =
    statusRead.state === "ready"
      ? readString(statusRead.data, "authority_generation", DEFAULT_AGGREGATE_UUID)
      : DEFAULT_AGGREGATE_UUID;
  const daemonRev = statusRead.state === "ready" ? readNumber(statusRead.data, "revision", 1) : 1;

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
        <Button
          className="control-button"
          onPress={() => {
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
        <Button
          className="control-button"
          onPress={() => {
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

      <ParityOperationDrawer spaceId="settings" transport={transport} />
    </section>
  );
}

export function SettingsSpace({ transport }: { transport: TransportAdapter }) {
  const headingId = useId();
  const [subView, setSubView] = useState<
    "profiles" | "guard_isolation" | "secrets" | "connectors" | "maintenance"
  >("profiles");

  return (
    <div className="space-stack" aria-labelledby={headingId}>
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
    </div>
  );
}
