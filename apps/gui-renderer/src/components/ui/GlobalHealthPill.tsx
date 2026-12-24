// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button, Dialog, DialogTrigger, Popover } from "react-aria-components";
import { Activity, ArrowRight, Cpu, ShieldCheck, Wifi } from "lucide-react";
import type { ConnectionNoticeState } from "../HomeConnectionNotice";
import { profilePage, type ProviderProfileRow } from "../../ipc/providerProfileViews";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import {
  asRecord,
  decodeRecordList,
  readOptionalNumber,
  readOptionalString,
  readString,
} from "../../spaces/shared";

type HealthSummary = {
  readonly status: string;
  readonly mode: string;
  readonly deadLetterCount: number;
};

type GuardSummary = {
  readonly guardMode: string;
  readonly healthStatus: string;
};

function decodeHealth(value: unknown): HealthSummary {
  const rec = asRecord(value);
  return {
    status: readString(rec, "status", "unknown"),
    mode: readString(rec, "mode", "ready"),
    deadLetterCount: readOptionalNumber(rec, "dead_letter_count") ?? 0,
  };
}

function decodeGuard(value: unknown): GuardSummary {
  if (value === null || value === undefined) {
    return { guardMode: "broker_only", healthStatus: "healthy" };
  }
  const rec = asRecord(value);
  return {
    guardMode: readString(rec, "guard_mode", "broker_only"),
    healthStatus: readString(rec, "health_status", "healthy"),
  };
}

function decodePendingApprovalsCount(value: unknown): number {
  return decodeRecordList(value, ["items", "pending_unknown_actions"]).filter(
    (rec) => readOptionalString(rec, "state") === "approval_required",
  ).length;
}

function decodeActiveProfiles(value: unknown): readonly ProviderProfileRow[] {
  return profilePage(value).profiles.filter((p) => p.subjectStatus !== "revoked");
}

const EMPTY_REQ: GuiQueryInput = { project_id: null, payload: {} };
const PROFILES_REQ: GuiQueryInput = {
  project_id: null,
  payload: { limit: 50, after_profile_id: null },
};

type HealthTone = "ok" | "warn" | "error";

export function GlobalHealthPill({
  transport,
  connectionState,
  enabled,
  refreshSignal,
}: {
  readonly transport: TransportAdapter;
  readonly connectionState: ConnectionNoticeState;
  readonly enabled: boolean;
  readonly refreshSignal: number;
}) {
  const runtime = useRuntimeContext();
  const [open, setOpen] = useState(false);

  // AUD-P5-UNLEASH-012 : exécuter les sondes de santé dès que `enabled` est vrai
  // (jamais uniquement quand le popover est ouvert), afin que la pastille reflète
  // immédiatement une panne de garde ou des validations en attente.
  const req = enabled ? EMPTY_REQ : null;
  const profilesReq = enabled ? PROFILES_REQ : null;

  const healthRead = useIpcRead(transport, "GetHealth", req, decodeHealth, refreshSignal);
  const guardRead = useIpcRead(transport, "ReadGuardHealth", req, decodeGuard, refreshSignal);
  const approvalsRead = useIpcRead(
    transport,
    "InspectRecovery",
    req,
    decodePendingApprovalsCount,
    refreshSignal,
  );
  const profilesRead = useIpcRead(
    transport,
    "ListProviderProfiles",
    profilesReq,
    decodeActiveProfiles,
    refreshSignal,
  );

  const summary = useMemo(() => {
    const unleashTone: HealthTone =
      connectionState === "disconnected"
        ? "error"
        : connectionState !== "connected" ||
            (healthRead.state === "ready" &&
              (healthRead.data.status === "degraded" || healthRead.data.deadLetterCount > 0))
          ? "warn"
          : "ok";
    const unleashLabel =
      connectionState === "disconnected"
        ? "Service hors ligne"
        : connectionState === "connecting"
          ? "Connexion en cours"
          : connectionState === "daemon non prêt"
            ? "Service en transition"
            : healthRead.state === "ready" && healthRead.data.status === "degraded"
              ? "Service dégradé"
              : "Opérationnel";

    const pendingApprovals = approvalsRead.state === "ready" ? approvalsRead.data : 0;
    const guardData = guardRead.state === "ready" ? guardRead.data : null;
    const guardProbeFailed = guardRead.state === "error";
    const guardTone: HealthTone = guardProbeFailed
      ? "error"
      : pendingApprovals > 0
        ? "warn"
        : guardData && guardData.guardMode !== "broker_only" && guardData.healthStatus !== "healthy"
          ? "error"
          : "ok";
    const guardLabel = guardProbeFailed
      ? "Santé de la garde indisponible"
      : pendingApprovals > 0
        ? `${String(pendingApprovals)} ${pendingApprovals > 1 ? "validations en attente" : "validation en attente"}`
        : guardData && guardData.guardMode !== "broker_only"
          ? guardData.healthStatus === "healthy"
            ? "Garde externe active"
            : "Garde externe à vérifier"
          : "Protection locale active";

    const profiles = profilesRead.state === "ready" ? profilesRead.data : [];
    const readyModels = profiles.filter(
      (p) => p.qualification === "qualified" || p.qualification === "ready",
    ).length;
    const modelsTone: HealthTone =
      profilesRead.state === "error"
        ? "warn"
        : readyModels > 0
          ? "ok"
          : profiles.length > 0
            ? "warn"
            : "warn";
    const modelsLabel =
      readyModels > 0
        ? `${String(readyModels)} ${readyModels > 1 ? "modèles prêts" : "modèle prêt"}`
        : profiles.length > 0
          ? `${String(profiles.length)} ${profiles.length > 1 ? "profils à qualifier" : "profil à qualifier"}`
          : "Aucun modèle configuré";

    const overallTone: HealthTone =
      unleashTone === "error" || guardTone === "error"
        ? "error"
        : unleashTone === "warn" || guardTone === "warn"
          ? "warn"
          : "ok";

    return {
      overallTone,
      unleashTone,
      unleashLabel,
      guardTone,
      guardLabel,
      pendingApprovals,
      modelsTone,
      modelsLabel,
      totalProfiles: profiles.length,
    };
  }, [approvalsRead, connectionState, guardRead, healthRead, profilesRead]);

  return (
    <DialogTrigger isOpen={open} onOpenChange={setOpen}>
      <Button
        className="ui-health-pill"
        data-testid="global-health-pill"
        data-tone={summary.overallTone}
        aria-label={`Santé globale : Unleash ${summary.unleashLabel}, Garde ${summary.guardLabel}, Modèles ${summary.modelsLabel}`}
      >
        <Activity size={14} strokeWidth={2} className="ui-health-icon" aria-hidden="true" />
        <span className="ui-health-dot" data-tone={summary.overallTone} aria-hidden="true" />
        <span className="ui-health-pill-text">Santé</span>
      </Button>
      <Popover className="ui-health-popover-shell" placement="bottom end" offset={8}>
        <Dialog
          className="ui-health-popover"
          aria-label="Diagnostic de santé global"
          data-testid="global-health-popover"
        >
          <div className="ui-health-popover-head">
            <strong>Santé de votre environnement</strong>
            <span className="ui-health-overall-badge" data-tone={summary.overallTone}>
              {summary.overallTone === "ok"
                ? "Tout fonctionne"
                : summary.overallTone === "warn"
                  ? "Attention requise"
                  : "Action requise"}
            </span>
          </div>

          <ul className="ui-health-list">
            <li
              className="ui-health-row"
              data-testid="global-health-status-unleash"
              data-tone={summary.unleashTone}
            >
              <Activity size={15} strokeWidth={1.85} aria-hidden="true" />
              <div className="ui-health-row-body">
                <strong>Service Unleash</strong>
                <span>{summary.unleashLabel}</span>
              </div>
              <span className="ui-health-dot" data-tone={summary.unleashTone} aria-hidden="true" />
            </li>

            <li
              className="ui-health-row"
              data-testid="global-health-status-guard"
              data-tone={summary.guardTone}
            >
              <ShieldCheck size={15} strokeWidth={1.85} aria-hidden="true" />
              <div className="ui-health-row-body">
                <strong>Garde de sécurité</strong>
                <span>{summary.guardLabel}</span>
              </div>
              <Button
                className="ui-health-jump"
                onPress={() => {
                  setOpen(false);
                  runtime.openSecurityGuard();
                }}
              >
                <span>Ouvrir</span>
                <ArrowRight size={12} strokeWidth={2} aria-hidden="true" />
              </Button>
            </li>

            <li
              className="ui-health-row"
              data-testid="global-health-status-models"
              data-tone={summary.modelsTone}
            >
              <Cpu size={15} strokeWidth={1.85} aria-hidden="true" />
              <div className="ui-health-row-body">
                <strong>Modèles IA</strong>
                <span>{summary.modelsLabel}</span>
              </div>
              <Button
                className="ui-health-jump"
                isDisabled={
                  runtime.remoteSession?.read_only === true && summary.totalProfiles === 0
                }
                onPress={() => {
                  setOpen(false);
                  if (summary.totalProfiles > 0 || runtime.remoteSession?.read_only === true) {
                    (runtime.openProviderSettings ?? runtime.openProviderWizard)();
                  } else {
                    runtime.openProviderWizard();
                  }
                }}
              >
                <span>{summary.totalProfiles > 0 ? "Gérer" : "Ajouter"}</span>
                <ArrowRight size={12} strokeWidth={2} aria-hidden="true" />
              </Button>
            </li>
          </ul>

          {runtime.runtimeMode === "web" ? (
            <div className="ui-health-web-footer">
              <Wifi size={13} strokeWidth={2} aria-hidden="true" />
              <span>
                Accès Web sécurisé · Flux temps réel{" "}
                {runtime.sseConnected ? "synchronisé" : "en reconnexion"}
              </span>
            </div>
          ) : null}
        </Dialog>
      </Popover>
    </DialogTrigger>
  );
}
