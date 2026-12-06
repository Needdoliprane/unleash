// SPDX-License-Identifier: Apache-2.0

import { useId } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import {
  asOptionalRecord,
  decodeRecordList,
  formatEnumLabel,
  readOptionalString,
} from "../spaces/shared";

export type ConnectionNoticeState = "connected" | "daemon non prêt" | "disconnected" | "connecting";

const recoveryRequest: GuiQueryInput = { project_id: null, payload: {} };

function decodeRecovery(value: unknown) {
  const root = asOptionalRecord(value) ?? {};
  const requests = decodeRecordList(
    Array.isArray(root.restore_requests)
      ? root.restore_requests
      : Array.isArray(root.requests)
        ? root.requests
        : [],
  );
  const latest = requests.at(-1) ?? {};
  const imports = Array.isArray(root.restore_imports) ? decodeRecordList(root.restore_imports) : [];
  const latestImport = imports.at(-1) ?? {};
  const manifest = asOptionalRecord(root.maintenance_manifest) ?? {};
  return {
    restoreId: readOptionalString(latest, "restore_id"),
    backupId: readOptionalString(latest, "backup_id"),
    state: readOptionalString(latest, "state"),
    blockedReason: readOptionalString(latest, "blocked_reason"),
    targetAuthorityGeneration: readOptionalString(latestImport, "target_authority_generation"),
    manifestCommandId: readOptionalString(manifest, "command_id"),
    frozenScopesCount: Array.isArray(root.frozen_scopes)
      ? decodeRecordList(root.frozen_scopes).length
      : 0,
    reason: readOptionalString(root, "reason"),
  };
}

type NoticeProps = {
  status: ConnectionNoticeState;
  mode: string | null;
  disconnectReason?: string | null;
  transport: TransportAdapter;
  refreshSignal: number;
  onRefresh: () => void;
  onOpenActivity: () => void;
};

function describeDisconnectHint(reason: string | null | undefined): string {
  if (!reason) {
    return "Impossible de joindre le daemon local. Vérifiez qu’un processus unleashd est actif pour votre session.";
  }
  if (/no such file or directory|non démarré|client daemon non initialisé/i.test(reason)) {
    return "Le socket local du daemon est absent : unleashd ne semble pas démarré sur cette session.";
  }
  if (/connection refused|econnrefused|epipe|broken pipe|socket[_ ]closed/i.test(reason)) {
    return "La connexion au socket local a été refusée ou interrompue : redémarrez unleashd puis réessayez.";
  }
  if (/service indisponible/i.test(reason)) {
    return "Le pont applicatif local ou le daemon est actuellement indisponible.";
  }
  return "Impossible de joindre le daemon local. Les données et les actions sont temporairement indisponibles.";
}

export function HomeConnectionNotice({
  status,
  mode,
  disconnectReason = null,
  transport,
  refreshSignal,
  onRefresh,
  onOpenActivity,
}: NoticeProps) {
  const headingId = useId();
  const isRecovery = status === "daemon non prêt" && mode === "read_only_recovery";
  const recovery = useIpcRead(
    transport,
    "InspectRecovery",
    isRecovery ? recoveryRequest : null,
    decodeRecovery,
    refreshSignal,
  );

  if (status === "connected") {
    return null;
  }

  return (
    <section
      className="mission-header-card home-connection-notice"
      aria-labelledby={headingId}
      data-testid="connected-home-summary"
    >
      {isRecovery ? (
        <RecoveryNotice
          headingId={headingId}
          data={recovery.state === "ready" ? recovery.data : (recovery.previousData ?? null)}
          onOpenActivity={onOpenActivity}
          onRefresh={onRefresh}
        />
      ) : status === "disconnected" ? (
        <div className="space-stack">
          <div role="alert">
            <h2 id={headingId} className="mission-title">
              Daemon Unleash déconnecté
            </h2>
            <p className="mission-objective">{describeDisconnectHint(disconnectReason)}</p>
          </div>
          <div className="home-connection-guide">
            <p>
              Pour démarrer le daemon local dans un terminal, lancez{" "}
              <code className="home-connection-cmd">unleashd</code> puis actualisez.
            </p>
            {disconnectReason ? (
              <details className="space-muted">
                <summary>Cause détaillée</summary>
                <code className="mono">{disconnectReason}</code>
              </details>
            ) : null}
          </div>
          <div className="space-actions">
            <Button className="control-button control-button-primary" onPress={onRefresh}>
              Réessayer la connexion
            </Button>
          </div>
        </div>
      ) : (
        <div role="status">
          <h2 id={headingId} className="mission-title">
            {status === "connecting" ? "Connexion au daemon Unleash…" : "Daemon en transition"}
          </h2>
          <p className="mission-objective">
            {status === "connecting"
              ? "Connexion à votre espace de travail en cours."
              : "Les données seront chargées dès que le daemon sera prêt."}
          </p>
          {status === "daemon non prêt" && mode ? (
            <details className="space-muted">
              <summary>Détails techniques</summary>
              <p>Mode daemon · {formatEnumLabel(mode)}</p>
            </details>
          ) : null}
        </div>
      )}
    </section>
  );
}

function RecoveryNotice({
  headingId,
  data,
  onOpenActivity,
  onRefresh,
}: Pick<NoticeProps, "onOpenActivity" | "onRefresh"> & {
  headingId: string;
  data: ReturnType<typeof decodeRecovery> | null;
}) {
  const handedOver = data?.state === "handed_over";
  const restorePath = data?.manifestCommandId ? `data/restored/${data.manifestCommandId}/` : null;

  return (
    <div data-testid="read-only-recovery-card">
      <div role="status">
        <h2 id={headingId} className="mission-title">
          Reprise en lecture seule
        </h2>
        {handedOver ? (
          <p className="mission-objective">
            La restauration est prête
            {restorePath ? (
              <>
                {" "}
                dans <code>{restorePath}</code>
              </>
            ) : null}
            . Pour poursuivre, arrêtez ce daemon et redémarrez-le sur la base restaurée.
          </p>
        ) : data?.state === "blocked" ? (
          <p className="mission-objective">
            La restauration est bloquée.{" "}
            {data.blockedReason ?? "Vérifiez les exécuteurs et les périmètres gelés."}
          </p>
        ) : (
          <p className="mission-objective">
            Les modifications restent suspendues jusqu’au redémarrage sur la base restaurée.
          </p>
        )}
        {data && data.frozenScopesCount > 0 ? (
          <p className="badge badge-attention">Périmètres gelés · {data.frozenScopesCount}</p>
        ) : null}
      </div>
      <div className="space-actions">
        <Button className="control-button" onPress={onOpenActivity}>
          Ouvrir Activité et sauvegardes
        </Button>
        <Button className="control-button" onPress={onRefresh}>
          Actualiser l’état
        </Button>
      </div>
      {data ? (
        <details className="space-muted space-mt-2">
          <summary>Détails techniques</summary>
          <dl className="mono">
            <div>
              <dt>mode</dt>
              <dd>mode=read_only_recovery</dd>
            </div>
            {data.state ? (
              <div>
                <dt>state</dt>
                <dd>{data.state}</dd>
              </div>
            ) : null}
            {data.reason ? (
              <div>
                <dt>reason</dt>
                <dd>{`reason=${data.reason}`}</dd>
              </div>
            ) : null}
            {data.restoreId ? (
              <div>
                <dt>restore_id</dt>
                <dd>{data.restoreId}</dd>
              </div>
            ) : null}
            {data.backupId ? (
              <div>
                <dt>backup_id</dt>
                <dd>{data.backupId}</dd>
              </div>
            ) : null}
            {data.targetAuthorityGeneration ? (
              <div>
                <dt>target_lineage</dt>
                <dd>{data.targetAuthorityGeneration}</dd>
              </div>
            ) : null}
          </dl>
        </details>
      ) : null}
    </div>
  );
}
