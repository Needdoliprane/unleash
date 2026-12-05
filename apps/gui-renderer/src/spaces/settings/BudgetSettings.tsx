// SPDX-License-Identifier: Apache-2.0

import { useCallback, useState } from "react";
import { Button } from "react-aria-components";
import type { TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { usdToMicros } from "../../ipc/usdAmount";
import { CommandFeedbackBox, QueryStateView, isValidUuid, useSpaceCommand } from "../shared";
import { decodeDaemonMeta, decodeSettings } from "./settingsReads";

const STATUS_REQUEST = { project_id: null, payload: {} };
const SETTINGS_REQUEST = { project_id: null, payload: { scope_kind: "user", scope_id: "default" } };

export function BudgetSettings({ transport }: { transport: TransportAdapter }) {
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
  const settings = settingsRead.state === "ready" ? settingsRead.data : null;
  const generation = daemon.state === "ready" ? daemon.data.authorityGeneration : null;
  const authorityReady = generation !== null && isValidUuid(generation);
  const limitText = poolText ?? String(settings?.maxActiveExecutions ?? "");
  const limit = Number(limitText);
  const canSaveLimit = Number.isInteger(limit) && limit >= 1 && limit <= 50;
  const budgetMicros = usdToMicros(budgetText);
  const command = useSpaceCommand(transport, refresh);

  return (
    <>
      <section className="panel-card space-panel" aria-label="Capacité des exécutions">
        <h3 className="panel-title">Exécutions simultanées</h3>
        <QueryStateView
          reading={settingsRead}
          emptyCheck={() => false}
          emptyLabel="Capacité inconnue."
          loadingLabel="Lecture de la capacité…"
          errorLabel="Impossible de lire la capacité."
          onRetry={refresh}
        >
          {(loaded) => (
            <>
              <div className="capacity-gauge">
                <label htmlFor="settings-capacity-range">
                  Limite configurée <strong>{loaded.maxActiveExecutions} / 50</strong>
                </label>
                <meter
                  id="settings-capacity-range"
                  min={0}
                  max={50}
                  value={loaded.maxActiveExecutions}
                />
              </div>
              <p className="space-subtitle">
                Réserve de contrôle {String(loaded.controlReservedUnits)}{" "}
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
                  isDisabled={!authorityReady || !canSaveLimit}
                  isPending={command.state.kind === "submitting"}
                  onPress={() => {
                    if (!authorityReady || !canSaveLimit) return;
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
              <details className="local-disclosure">
                <summary>Détails techniques</summary>
                <dl className="space-kv-list space-mt-2">
                  <div>
                    <dt>Rétention</dt>
                    <dd>{loaded.retentionVersion}</dd>
                  </div>
                  <div>
                    <dt>Politiques de modèles</dt>
                    <dd>{loaded.modelPolicyVersionsCount}</dd>
                  </div>
                  <div>
                    <dt>Révision</dt>
                    <dd>{loaded.revision}</dd>
                  </div>
                  <div>
                    <dt>Mode de réserve</dt>
                    <dd>{loaded.controlReserveMode}</dd>
                  </div>
                  <div>
                    <dt>Rafale de contrôle</dt>
                    <dd>{loaded.controlBurstLimit}</dd>
                  </div>
                  <div>
                    <dt>Escalade de checkpoint</dt>
                    <dd>{loaded.checkpointEscalationS} s</dd>
                  </div>
                  <div>
                    <dt>Poids des projets</dt>
                    <dd>{loaded.projectWeight}</dd>
                  </div>
                </dl>
              </details>
            </>
          )}
        </QueryStateView>
      </section>

      <section className="panel-card space-panel" aria-label="Budget global">
        <h3 className="panel-title">Budget global des modèles</h3>
        <p className="space-subtitle">
          Fixez le plafond de dépense en dollars américains, tous projets confondus.
        </p>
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
            isDisabled={!authorityReady || !settings || budgetMicros === null}
            isPending={command.state.kind === "submitting"}
            onPress={() => {
              if (!authorityReady || !settings || budgetMicros === null) return;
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
