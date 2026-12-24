// SPDX-License-Identifier: Apache-2.0

import { useCallback, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { BudgetAllocationChart } from "../../components/charts/BudgetAllocationChart";
import { CapacityGaugeChart } from "../../components/charts/CapacityGaugeChart";
import { ModelCostComparisonChart } from "../../components/charts/ModelCostComparisonChart";
import { TechnicalDetails } from "../../components/ui/TechnicalDetails";
import { profilePage } from "../../ipc/providerProfileViews";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { usdToMicros } from "../../ipc/usdAmount";
import { CommandFeedbackBox, QueryStateView, isValidUuid, useSpaceCommand } from "../shared";
import { decodeDaemonMeta, decodeSettings } from "./settingsReads";

const STATUS_REQUEST = { project_id: null, payload: {} };
const SETTINGS_REQUEST = { project_id: null, payload: { scope_kind: "user", scope_id: "default" } };
const PROFILES_REQUEST = { project_id: null, payload: { limit: 50, after_profile_id: null } };

function decodeProfiles(value: unknown) {
  return profilePage(value).profiles;
}

export function BudgetSettings({
  transport,
  projectId = null,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [attempt, setAttempt] = useState(0);
  const [poolText, setPoolText] = useState<string | null>(null);
  const [budgetText, setBudgetText] = useState("");
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const daemon = useIpcRead(
    transport,
    "GetDaemonStatus",
    STATUS_REQUEST,
    decodeDaemonMeta,
    attempt,
  );
  const settingsRead = useIpcRead(
    transport,
    "ReadSettings",
    SETTINGS_REQUEST,
    decodeSettings,
    attempt,
  );
  const projectSettingsReq = useMemo<GuiQueryInput | null>(
    () =>
      projectId && projectId.trim().length > 0
        ? { project_id: projectId, payload: { scope_kind: "project", scope_id: projectId } }
        : null,
    [projectId],
  );
  const projectSettingsRead = useIpcRead(
    transport,
    "ReadSettings",
    projectSettingsReq,
    decodeSettings,
    attempt,
  );
  const profilesRead = useIpcRead(
    transport,
    "ListProviderProfiles",
    PROFILES_REQUEST,
    decodeProfiles,
    attempt,
  );
  const settings = settingsRead.state === "ready" ? settingsRead.data : null;
  const projectPolicyCount =
    projectSettingsRead.state === "ready" ? projectSettingsRead.data.modelPolicyVersionsCount : 0;
  const totalModelPolicyCount = (settings?.modelPolicyVersionsCount ?? 0) + projectPolicyCount;
  const generation = daemon.state === "ready" ? daemon.data.authorityGeneration : null;
  const authorityReady = generation !== null && isValidUuid(generation);
  const limitText = poolText ?? String(settings?.maxActiveExecutions ?? "");
  const limit = Number(limitText);
  const canSaveLimit = Number.isInteger(limit) && limit >= 1 && limit <= 50;
  const budgetMicros = usdToMicros(budgetText);
  const previewBudgetUsd = budgetMicros !== null ? budgetMicros / 1_000_000 : null;
  const command = useSpaceCommand(transport, refresh);

  return (
    <>
      <section className="panel-card space-panel" aria-label="Capacité des exécutions">
        <div className="panel-header">
          <div>
            <h3 className="panel-title">Exécutions simultanées</h3>
            <p className="space-subtitle">
              Admission globale partagée entre agents, workflows et sondes (plafond 50).
            </p>
          </div>
        </div>
        <QueryStateView
          reading={settingsRead}
          emptyCheck={() => false}
          emptyLabel="Capacité inconnue."
          loadingLabel="Lecture de la capacité…"
          errorLabel="Impossible de lire la capacité."
          onRetry={refresh}
        >
          {(loaded) => (
            <div className="ui-budget-layout">
              <CapacityGaugeChart
                activeSlots={null}
                configuredLimit={loaded.maxActiveExecutions}
                hardMaxLimit={50}
                controlReservedUnits={loaded.controlReservedUnits}
                controlReserveMode={loaded.controlReserveMode}
                title="Limite d’admission configurée"
              />
              <div className="ui-budget-controls">
                <p className="space-subtitle">
                  Limite configurée : {loaded.maxActiveExecutions} places sur 50 · Réserve de
                  contrôle {String(loaded.controlReservedUnits)}{" "}
                  {loaded.controlReserveMode === "soft" ? "(souple)" : "(dure)"}
                </p>
                <div className="space-inline-form">
                  <label className="space-field">
                    <span>Nouveau maximum (1 à 50)</span>
                    <input
                      type="number"
                      min={1}
                      max={50}
                      className="control-input"
                      value={limitText}
                      onChange={(event) => {
                        setPoolText(event.currentTarget.value);
                      }}
                    />
                  </label>
                  <Button
                    className="control-button control-button-primary"
                    isDisabled={
                      readOnlySession ||
                      command.state.kind === "submitting" ||
                      !authorityReady ||
                      !canSaveLimit
                    }
                    isPending={command.state.kind === "submitting"}
                    onPress={() => {
                      if (
                        readOnlySession ||
                        command.state.kind === "submitting" ||
                        !authorityReady ||
                        !canSaveLimit
                      )
                        return;
                      void command.submit("SetSettings", {
                        aggregateId: generation,
                        expectedRevision: loaded.revision,
                        payload: {
                          scope_kind: "user",
                          scope_id: "default",
                          patch: {
                            confirm_retention_shortening: false,
                            execution_pool: {
                              max_active_executions: limit,
                              control_reserve_mode: loaded.controlReserveMode,
                              control_reserved_units: loaded.controlReservedUnits,
                              control_burst_limit: loaded.controlBurstLimit,
                              checkpoint_escalation_s: loaded.checkpointEscalationS,
                              project_weight: loaded.projectWeight,
                            },
                          },
                        },
                      });
                    }}
                  >
                    Enregistrer la capacité
                  </Button>
                </div>
                <TechnicalDetails
                  title="Détails techniques"
                  entries={[
                    { label: "Rétention", value: loaded.retentionVersion },
                    { label: "Politiques de modèles", value: totalModelPolicyCount },
                    { label: "Révision", value: loaded.revision },
                    { label: "Mode de réserve", value: loaded.controlReserveMode },
                    { label: "Rafale de contrôle", value: loaded.controlBurstLimit },
                    {
                      label: "Escalade de checkpoint",
                      value: `${String(loaded.checkpointEscalationS)} s`,
                    },
                    { label: "Poids des projets", value: loaded.projectWeight },
                  ]}
                />
              </div>
            </div>
          )}
        </QueryStateView>
      </section>

      <section className="panel-card space-panel" aria-label="Budget global">
        <div className="panel-header">
          <div>
            <h3 className="panel-title">Budget global des modèles</h3>
            <p className="space-subtitle">
              Fixez le plafond de dépense en dollars américains, tous projets confondus.
            </p>
          </div>
        </div>
        <div className="ui-budget-layout">
          <BudgetAllocationChart
            previewLimitUsd={previewBudgetUsd}
            modelPolicyCount={totalModelPolicyCount}
          />
          <div className="ui-budget-controls">
            <div className="space-inline-form">
              <label className="space-field">
                <span>Nouveau plafond en USD</span>
                <input
                  className="control-input"
                  inputMode="decimal"
                  placeholder="Ex. 10,00"
                  value={budgetText}
                  onChange={(event) => {
                    setBudgetText(event.currentTarget.value);
                  }}
                />
              </label>
              <Button
                className="control-button control-button-primary"
                isDisabled={
                  readOnlySession ||
                  command.state.kind === "submitting" ||
                  !authorityReady ||
                  !settings ||
                  budgetMicros === null
                }
                isPending={command.state.kind === "submitting"}
                onPress={() => {
                  if (
                    readOnlySession ||
                    command.state.kind === "submitting" ||
                    !authorityReady ||
                    !settings ||
                    budgetMicros === null
                  )
                    return;
                  void command.submit("SetSettings", {
                    aggregateId: generation,
                    expectedRevision: settings.revision,
                    payload: {
                      scope_kind: "user",
                      scope_id: "default",
                      patch: {
                        budget_account: {
                          scope_type: "global",
                          scope_id: "global",
                          currency: "USD",
                          limit_micros: budgetMicros,
                        },
                      },
                    },
                  });
                }}
              >
                Enregistrer le budget
              </Button>
            </div>
            {budgetText.trim() && budgetMicros === null ? (
              <p role="status" className="space-subtitle">
                Saisissez un montant positif ou nul, avec six décimales au maximum.
              </p>
            ) : null}
          </div>
        </div>
        <div className="space-mt-3">
          <ModelCostComparisonChart
            profiles={profilesRead.state === "ready" ? profilesRead.data : []}
          />
        </div>
      </section>

      <CommandFeedbackBox
        state={command.state}
        testId="settings-budget-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
    </>
  );
}
