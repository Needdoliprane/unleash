// SPDX-License-Identifier: Apache-2.0

import { useCallback, useState } from "react";
import { Button } from "react-aria-components";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { newUuid } from "../../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  formatEnumLabel,
  isValidUuid,
  useSpaceCommand,
} from "../shared";
import { decodeDaemonMeta } from "./settingsReads";

const STATUS_REQUEST = { project_id: null, payload: {} };

export function MaintenanceSettings({
  transport,
  projectId = null,
  onMutation,
}: {
  transport: TransportAdapter;
  projectId?: string | null | undefined;
  onMutation?: (() => void) | undefined;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [attempt, setAttempt] = useState(0);
  const [confirmPurgeHistory, setConfirmPurgeHistory] = useState(false);
  const [confirmStopDaemon, setConfirmStopDaemon] = useState(false);
  const statusRead = useIpcRead(
    transport,
    "GetDaemonStatus",
    STATUS_REQUEST,
    decodeDaemonMeta,
    attempt,
  );
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (op) => {
    refresh();
    if (op === "StopDaemon") {
      onMutation?.();
    }
  });

  const submitting = cmd.state.kind === "submitting";
  const generation = statusRead.state === "ready" ? statusRead.data.authorityGeneration : null;
  const daemonRev = statusRead.state === "ready" ? statusRead.data.revision : null;
  const canStopDaemon = Boolean(
    !readOnlySession &&
    !submitting &&
    generation &&
    isValidUuid(generation) &&
    daemonRev !== null &&
    confirmStopDaemon,
  );

  return (
    <section
      className="panel-card space-panel"
      aria-label="Maintenance, rétention et service local"
    >
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Maintenance</h3>
          <p className="space-subtitle">
            {statusRead.state === "ready" && statusRead.data.mode
              ? formatEnumLabel(statusRead.data.mode)
              : statusRead.state === "error"
                ? "État du service indisponible"
                : "Lecture de l’état du service…"}
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser l’état
        </Button>
      </div>

      <div className="space-actions">
        <Button
          className="control-button"
          isPending={submitting}
          isDisabled={readOnlySession || submitting || !projectId || !isValidUuid(projectId)}
          onPress={() => {
            if (readOnlySession || submitting || !projectId || !isValidUuid(projectId)) {
              return;
            }
            void cmd.submit("RebuildIndex", {
              projectId,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: {
                scope: "project",
                reason: "Reconstruction demandée depuis Maintenance",
              },
            });
          }}
        >
          Reconstruire l’index
        </Button>
      </div>
      {!projectId ? (
        <p className="space-muted">
          Sélectionnez un projet actif dans la barre supérieure pour reconstruire son index.
        </p>
      ) : null}

      <details className="local-disclosure">
        <summary>Entretien avancé</summary>
        <div className="space-warning-box space-mt-3">
          <label className="space-checkbox">
            <input
              type="checkbox"
              checked={confirmPurgeHistory}
              onChange={(e) => {
                setConfirmPurgeHistory(e.currentTarget.checked);
              }}
            />
            <span>Confirmer la purge irréversible selon la politique de rétention</span>
          </label>
          <Button
            className="control-button"
            isPending={submitting}
            isDisabled={readOnlySession || submitting || !confirmPurgeHistory}
            onPress={() => {
              if (readOnlySession || submitting || !confirmPurgeHistory) {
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
            Purger l’historique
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
            <span>Confirmer l’arrêt contrôlé du service local</span>
          </label>
          <Button
            className="control-button"
            isPending={submitting}
            isDisabled={!canStopDaemon}
            onPress={() => {
              if (!canStopDaemon || !generation || daemonRev === null) {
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
            Arrêter le service
          </Button>
        </div>

        <details className="local-disclosure space-mt-2">
          <summary>Détails techniques de rétention</summary>
          <p className="space-muted">
            Politique de purge active : <code>unleash.retention.default.v1</code>.
          </p>
        </details>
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

      <ParityOperationDrawer
        spaceId="settings"
        transport={transport}
        defaultAggregateId={generation}
      />
    </section>
  );
}
