// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../../components/SmartField";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { newUuid } from "../../ipc/uuid";
import {
  CommandFeedbackBox,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  formatEnumLabel,
  isValidUuid,
  readOptionalString,
  readString,
  sanitizeDaemonErrorText,
  useSpaceCommand,
} from "../shared";

type KnownBackupRow = {
  readonly backupId: string;
  readonly occurredAt: string;
};

type BackupManifestView = {
  readonly backupId: string;
  readonly state: string;
  readonly actionState: string;
  readonly lineageStatus: string;
  readonly manifestDigest: string | null;
  readonly blockedReason: string | null;
};

function decodeKnownBackups(value: unknown): KnownBackupRow[] {
  const rows = decodeRecordList(value, ["items", "events"]);
  const byId = new Map<string, KnownBackupRow>();
  for (const rec of rows) {
    const evType = readString(rec, "event_type", "");
    if (evType !== "BackupRequested" && evType !== "BackupValidated") {
      continue;
    }
    const payload = asOptionalRecord(rec.payload);
    const candidate =
      (payload ? readOptionalString(payload, "backup_id") : null) ??
      readOptionalString(rec, "aggregate_id");
    if (!candidate || !isValidUuid(candidate)) {
      continue;
    }
    if (!byId.has(candidate)) {
      byId.set(candidate, {
        backupId: candidate,
        occurredAt: readString(rec, "occurred_at", ""),
      });
    }
  }
  return Array.from(byId.values());
}

function decodeBackupManifest(value: unknown): BackupManifestView {
  const rec = asRecord(value);
  const backupId = readOptionalString(rec, "backup_id");
  if (!backupId) {
    throw new Error("Manifeste de sauvegarde illisible");
  }
  return {
    backupId,
    state: readString(rec, "state", "unknown"),
    actionState: readString(rec, "action_state", "unknown"),
    lineageStatus: readString(rec, "lineage_status", "unknown"),
    manifestDigest: readOptionalString(rec, "manifest_digest"),
    blockedReason: readOptionalString(rec, "blocked_reason"),
  };
}

function sanitizeBackupCheckError(raw: string): string {
  // Éviter de révéler des chemins absolus du système de fichiers (`A04-111`).
  return sanitizeDaemonErrorText(raw).replace(
    /\/(?:[A-Za-z0-9_.-]+\/)+[A-Za-z0-9_.-]*/g,
    "[chemin interne]",
  );
}

type InvalidBackupRecord = {
  readonly checkedAt: string;
  readonly reason: string;
  readonly code: string | null;
};

const BACKUP_DATE = new Intl.DateTimeFormat("fr-FR", { dateStyle: "medium", timeStyle: "short" });

function backupLabel(item: KnownBackupRow, index: number) {
  const date = new Date(item.occurredAt);
  return Number.isNaN(date.valueOf())
    ? item.occurredAt === "session"
      ? "Créée pendant cette session"
      : `Sauvegarde ${String(index + 1)}`
    : BACKUP_DATE.format(date);
}

export function BackupsPanel({
  transport,
  daemonReady = true,
  showHeading = true,
  onMutation,
}: {
  transport: TransportAdapter;
  daemonReady?: boolean;
  showHeading?: boolean;
  onMutation?: (() => void) | undefined;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [attempt, setAttempt] = useState(0);
  const [backupId, setBackupId] = useState<string | null>(null);
  const [sessionBackupIds, setSessionBackupIds] = useState<string[]>([]);
  const [manualBackupInput, setManualBackupInput] = useState("");
  const [restoreConfirmTarget, setRestoreConfirmTarget] = useState<string | null>(null);
  const [invalidBackupsById, setInvalidBackupsById] = useState<
    Readonly<Record<string, InvalidBackupRecord>>
  >({});
  const [validatedBackupsById, setValidatedBackupsById] = useState<
    Readonly<Record<string, { readonly checkedAt: string; readonly ref: string | null }>>
  >({});
  const lastBackupTargetRef = useRef<string | null>(null);
  const backupEventsReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady
        ? { project_id: null, payload: { event_type: "BackupRequested", page_size: 20 } }
        : null,
    [daemonReady],
  );

  const knownBackupsRead = useIpcRead(
    transport,
    "SearchEvents",
    backupEventsReq,
    decodeKnownBackups,
    attempt,
  );

  const knownBackups = useMemo<KnownBackupRow[]>(() => {
    const discovered = knownBackupsRead.state === "ready" ? knownBackupsRead.data : [];
    const seen = new Set(discovered.map((b) => b.backupId));
    const extras: KnownBackupRow[] = sessionBackupIds
      .filter((id) => !seen.has(id))
      .map((id) => ({ backupId: id, occurredAt: "session" }));
    return [...extras, ...discovered];
  }, [knownBackupsRead, sessionBackupIds]);

  const effectiveBackupId = useMemo(() => {
    const manual = manualBackupInput.trim();
    if (manual) {
      return isValidUuid(manual) ? manual : null;
    }
    if (backupId && isValidUuid(backupId)) {
      return backupId;
    }
    return knownBackups[0]?.backupId ?? null;
  }, [backupId, knownBackups, manualBackupInput]);

  const backupManifestReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && effectiveBackupId && isValidUuid(effectiveBackupId)
        ? { project_id: null, payload: { backup_id: effectiveBackupId } }
        : null,
    [daemonReady, effectiveBackupId],
  );
  const backupManifestRead = useIpcRead(
    transport,
    "GetBackupManifest",
    backupManifestReq,
    decodeBackupManifest,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const backupState = backupManifestRead.state === "ready" ? backupManifestRead.data.state : null;
  const backupActionState =
    backupManifestRead.state === "ready" ? backupManifestRead.data.actionState : null;
  const isTerminalBackupState =
    backupState === "completed" ||
    backupState === "validated" ||
    backupState === "invalid" ||
    backupState === "failed" ||
    backupState === "blocked" ||
    backupState === "cancelled";
  useEffect(() => {
    if (
      !daemonReady ||
      !backupState ||
      isTerminalBackupState ||
      (backupState !== "claimed" &&
        backupState !== "requested" &&
        backupState !== "authorizing" &&
        backupState !== "dispatching" &&
        backupState !== "executing" &&
        backupState !== "running" &&
        backupState !== "pending" &&
        backupActionState !== "dispatching" &&
        backupActionState !== "authorizing")
    ) {
      return;
    }
    const timer = window.setInterval(() => {
      refresh();
    }, 900);
    return () => {
      window.clearInterval(timer);
    };
  }, [backupActionState, backupState, daemonReady, isTerminalBackupState, refresh]);
  const cmd = useSpaceCommand(
    transport,
    (op, receipt) => {
      if (op === "RequestBackup" && receipt.aggregate_id) {
        setBackupId(receipt.aggregate_id);
        setSessionBackupIds((prev) =>
          prev.includes(receipt.aggregate_id) ? prev : [receipt.aggregate_id, ...prev],
        );
        setRestoreConfirmTarget(null);
      } else if (op === "ValidateBackup") {
        const targetBackup = lastBackupTargetRef.current ?? effectiveBackupId;
        if (targetBackup) {
          setInvalidBackupsById((prev) => {
            if (!(targetBackup in prev)) {
              return prev;
            }
            return Object.fromEntries(Object.entries(prev).filter(([key]) => key !== targetBackup));
          });
          setValidatedBackupsById((prev) => ({
            ...prev,
            [targetBackup]: {
              checkedAt: new Date().toLocaleTimeString("fr-FR"),
              ref: receipt.result_ref ?? null,
            },
          }));
        }
      } else if (op === "RestoreBackup") {
        setRestoreConfirmTarget(null);
        onMutation?.();
      }
      refresh();
    },
    (op, details) => {
      if (op === "ValidateBackup" || op === "RestoreBackup") {
        const targetBackup = lastBackupTargetRef.current ?? effectiveBackupId;
        if (targetBackup) {
          setRestoreConfirmTarget(null);
          setInvalidBackupsById((prev) => ({
            ...prev,
            [targetBackup]: {
              checkedAt: new Date().toLocaleTimeString("fr-FR"),
              reason: sanitizeBackupCheckError(details.message),
              code: details.code,
            },
          }));
          setValidatedBackupsById((prev) => {
            if (!(targetBackup in prev)) {
              return prev;
            }
            return Object.fromEntries(Object.entries(prev).filter(([key]) => key !== targetBackup));
          });
        }
      }
      refresh();
    },
    (op, receipt) => {
      if (op === "ValidateBackup" || op === "RestoreBackup") {
        const targetBackup = lastBackupTargetRef.current ?? effectiveBackupId;
        if (targetBackup && (receipt.state === "rejected" || receipt.state === "blocked")) {
          setRestoreConfirmTarget(null);
          setInvalidBackupsById((prev) => ({
            ...prev,
            [targetBackup]: {
              checkedAt: new Date().toLocaleTimeString("fr-FR"),
              reason: `Contrôle refusé (${formatEnumLabel(receipt.state)})`,
              code: null,
            },
          }));
        }
      }
      refresh();
    },
  );

  const isSelectedBackupInvalid = Boolean(
    (effectiveBackupId && invalidBackupsById[effectiveBackupId]) ||
    (backupManifestRead.state === "ready" &&
      (backupManifestRead.data.state === "invalid" ||
        backupManifestRead.data.blockedReason !== null ||
        backupManifestRead.data.actionState === "observed_failure")),
  );
  const selectedBackupInvalidReason =
    (effectiveBackupId ? invalidBackupsById[effectiveBackupId] : undefined) ??
    (backupManifestRead.state === "ready" && backupManifestRead.data.blockedReason
      ? {
          checkedAt: "manifeste",
          reason: sanitizeBackupCheckError(backupManifestRead.data.blockedReason),
          code: null,
        }
      : null);
  const submitting = cmd.state.kind === "submitting";
  const selectedBackupValidated = effectiveBackupId
    ? (validatedBackupsById[effectiveBackupId] ?? null)
    : null;

  return (
    <section className="panel-card space-panel" aria-label="Sauvegardes et restauration">
      {showHeading ? <h3 className="panel-title">Sauvegardes et restauration</h3> : null}
      <p className="space-muted">
        Conservez une copie des données du service. Vérifiez la sauvegarde avant de la restaurer.
      </p>
      <div className="space-form-grid">
        <SmartField
          label="Sauvegarde"
          value={
            knownBackups.some((item) => item.backupId === effectiveBackupId)
              ? (effectiveBackupId ?? "")
              : ""
          }
          options={knownBackups.map((item, index) => ({
            value: item.backupId,
            label: backupLabel(item, index),
            description: invalidBackupsById[item.backupId] ? "Invalide" : "Sauvegarde enregistrée",
            keywords: [item.backupId],
          }))}
          emptyMessage="Aucune sauvegarde disponible."
          placeholder="Rechercher par date"
          onValueChange={(nextId) => {
            setManualBackupInput("");
            setBackupId(nextId || null);
            setRestoreConfirmTarget(null);
          }}
        />
      </div>
      <details className="local-disclosure">
        <summary>Choisir une sauvegarde par identifiant</summary>
        <label className="space-field space-mt-2">
          <span>Identifiant de sauvegarde</span>
          <input
            className="control-input mono"
            value={manualBackupInput}
            onChange={(event) => {
              setManualBackupInput(event.currentTarget.value);
              setRestoreConfirmTarget(null);
            }}
          />
        </label>
        {manualBackupInput.trim() && !isValidUuid(manualBackupInput.trim()) ? (
          <p role="status" className="space-subtitle">
            Vérifiez l’identifiant de sauvegarde.
          </p>
        ) : null}
      </details>

      <div className="space-receipt-card space-mt-2" data-testid="selected-backup-summary">
        {effectiveBackupId ? (
          <>
            <div className="header-meta">
              <strong>Sauvegarde sélectionnée</strong>
              {isSelectedBackupInvalid ? (
                <span className="badge badge-danger">Invalide</span>
              ) : selectedBackupValidated ? (
                <span className="badge badge-success">
                  Manifeste validé ({selectedBackupValidated.checkedAt})
                </span>
              ) : null}
              {backupManifestRead.state === "ready" ? (
                <>
                  <span
                    className={`badge ${
                      isSelectedBackupInvalid
                        ? "badge-danger"
                        : backupManifestRead.data.state === "validated" ||
                            backupManifestRead.data.state === "completed"
                          ? "badge-success"
                          : "badge-attention"
                    }`}
                  >
                    {backupManifestRead.data.state === "executing"
                      ? "En cours d’exécution"
                      : backupManifestRead.data.state === "authorizing"
                        ? "Autorisation en cours"
                        : formatEnumLabel(backupManifestRead.data.state)}
                  </span>
                  {backupManifestRead.data.actionState === "approval_required" ? (
                    <span className="badge badge-attention">Approbation requise</span>
                  ) : null}
                </>
              ) : backupManifestRead.state === "error" ? (
                <span className="badge badge-danger">Manifeste indisponible</span>
              ) : (
                <span className="badge">Lecture manifeste…</span>
              )}
            </div>
            {backupManifestRead.state === "ready" &&
            backupManifestRead.data.actionState === "approval_required" ? (
              <div className="space-muted space-mt-1" role="status">
                Approbation humaine GuardPort requise — examinez la demande dans Paramètres →
                Sécurité &amp; Garde.
              </div>
            ) : null}
            {selectedBackupInvalidReason ? (
              <div className="space-error-box space-mt-1" role="alert">
                <span>
                  Dernier contrôle ({selectedBackupInvalidReason.checkedAt}) :{" "}
                  {selectedBackupInvalidReason.reason} — restauration bloquée tant qu&apos;une
                  nouvelle validation ne confirme pas l&apos;intégrité.
                </span>
              </div>
            ) : null}
            <details className="local-disclosure">
              <summary>Détails techniques de la sauvegarde</summary>
              <div className="mono">Identifiant {effectiveBackupId}</div>
              {backupManifestRead.state === "ready" ? (
                <dl className="space-kv-list space-mt-2">
                  <div>
                    <dt>Lignée</dt>
                    <dd>{formatEnumLabel(backupManifestRead.data.lineageStatus)}</dd>
                  </div>
                  <div>
                    <dt>Action GuardPort</dt>
                    <dd>{formatEnumLabel(backupManifestRead.data.actionState)}</dd>
                  </div>
                  <div>
                    <dt>Empreinte</dt>
                    <dd className="mono">
                      {backupManifestRead.data.manifestDigest ?? "Indisponible"}
                    </dd>
                  </div>
                </dl>
              ) : null}
            </details>
            {backupManifestRead.state === "ready" && backupManifestRead.data.blockedReason ? (
              <div className="badge badge-danger space-mt-1">
                blocage : {sanitizeBackupCheckError(backupManifestRead.data.blockedReason)}
              </div>
            ) : null}
          </>
        ) : (
          <span className="space-muted">
            Aucune sauvegarde sélectionnée — créez ou choisissez une sauvegarde existante.
          </span>
        )}
      </div>

      <div className="space-actions space-mt-2">
        <Button
          className="control-button control-button-primary"
          isPending={submitting}
          isDisabled={readOnlySession || submitting || !daemonReady}
          onPress={() => {
            if (readOnlySession || submitting) return;
            void cmd.submit("RequestBackup", {
              projectId: null,
              aggregateId: newUuid(),
              expectedRevision: 0,
              payload: {},
            });
          }}
        >
          Créer une sauvegarde
        </Button>
        <Button
          className="control-button"
          isPending={submitting}
          isDisabled={readOnlySession || submitting || !daemonReady || !effectiveBackupId}
          onPress={() => {
            if (readOnlySession || submitting || !effectiveBackupId) {
              return;
            }
            lastBackupTargetRef.current = effectiveBackupId;
            void cmd.submit("ValidateBackup", {
              projectId: null,
              aggregateId: effectiveBackupId,
              expectedRevision: 0,
              payload: { backup_id: effectiveBackupId },
            });
          }}
        >
          Valider la sauvegarde
        </Button>
        <Button
          className="control-button"
          isDisabled={
            readOnlySession ||
            submitting ||
            !daemonReady ||
            !effectiveBackupId ||
            isSelectedBackupInvalid
          }
          onPress={() => {
            if (readOnlySession || submitting || !effectiveBackupId || isSelectedBackupInvalid) {
              return;
            }
            setRestoreConfirmTarget(effectiveBackupId);
          }}
        >
          Restaurer la sauvegarde
        </Button>
      </div>

      {restoreConfirmTarget ? (
        <div
          className="space-warning-box space-mt-2"
          role="region"
          aria-label="Confirmation de restauration de sauvegarde"
          data-testid="restore-backup-confirmation"
        >
          <div>
            <strong>Confirmation requise — restauration de la sauvegarde sélectionnée</strong>
            <p className="space-muted backup-confirm-note">
              État :{" "}
              {backupManifestRead.state === "ready"
                ? formatEnumLabel(backupManifestRead.data.state)
                : "validation recommandée avant restauration"}{" "}
              · Impact : passage exclusif en mode reprise en lecture seule puis bascule manuelle
              requise vers la lignée restaurée.
            </p>
            <details className="local-disclosure space-mt-1">
              <summary>Détails techniques</summary>
              <p className="mono">Sauvegarde : {restoreConfirmTarget}</p>
              {backupManifestRead.state === "ready" && backupManifestRead.data.manifestDigest ? (
                <p className="mono">Empreinte : {backupManifestRead.data.manifestDigest}</p>
              ) : null}
            </details>
          </div>
          <div className="header-meta">
            <Button
              className="control-button"
              onPress={() => {
                setRestoreConfirmTarget(null);
              }}
            >
              Annuler
            </Button>
            <Button
              className="control-button control-button-primary"
              isPending={submitting}
              isDisabled={
                readOnlySession ||
                submitting ||
                !daemonReady ||
                isSelectedBackupInvalid ||
                restoreConfirmTarget !== effectiveBackupId
              }
              onPress={() => {
                if (readOnlySession || submitting) return;
                lastBackupTargetRef.current = restoreConfirmTarget;
                const expectedDigest =
                  backupManifestRead.state === "ready" &&
                  backupManifestRead.data.backupId === restoreConfirmTarget
                    ? backupManifestRead.data.manifestDigest
                    : null;
                void cmd.submit("RestoreBackup", {
                  projectId: null,
                  aggregateId: restoreConfirmTarget,
                  expectedRevision: 0,
                  payload: {
                    backup_id: restoreConfirmTarget,
                    confirm_exclusive_recovery: true,
                    ...(expectedDigest ? { expected_manifest_digest: expectedDigest } : {}),
                  },
                });
              }}
            >
              Confirmer la restauration
            </Button>
          </div>
        </div>
      ) : null}
      <CommandFeedbackBox
        state={cmd.state}
        testId="backups-command-feedback"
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
