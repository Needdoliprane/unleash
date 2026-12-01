// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  extractErrorDetails,
  readNumber,
  readOptionalString,
  readString,
  useSpaceCommand,
} from "./shared";

type TemplateRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string | null;
  readonly status: string;
  readonly label: string;
  readonly summary: string;
};

type AutomationRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string | null;
  readonly status: string;
};

type SetupPreviewState =
  | { readonly status: "idle" }
  | { readonly status: "loading" }
  | { readonly status: "ready"; readonly data: Record<string, unknown> }
  | { readonly status: "error"; readonly message: string };

const Q20_TEMPLATE_META: Readonly<Record<string, { label: string; summary: string }>> = {
  "template.reconcile-csv": {
    label: "Rapprocher deux exports CSV (recommandé par défaut)",
    summary: "Sans dépôt ni agent · complétion mécanique",
  },
  "template.replay-rows": {
    label: "Rejouer une procédure publiée ligne par ligne",
    summary: "Profil v1.2 for_each · runtime navigateur si requis",
  },
  "template.supervised-report": {
    label: "Rapport avec supervision par blocs",
    summary: "Max 1 appel / 1 USD · fournisseur actif requis",
  },
  "template.learn-browser": {
    label: "Apprendre une procédure navigateur (LearnAutomation)",
    summary: "Mandat de conception 2 USD · runtime navigateur requis",
  },
  "template.dev-merge-only": {
    label: "Développer puis intégrer (workflow.merge-only)",
    summary: "Workflow de développement sans test ni audit imposé · dépôt enregistré requis",
  },
  "template.dev-feature": {
    label: "Feature parallèle et intégration décidée (workflow.feature)",
    summary: "Workflow de développement parallèle · dépôt enregistré requis",
  },
};

function decodeTemplates(value: unknown): TemplateRow[] {
  const rows = decodeRecordList(value, ["templates", "items"]);
  return rows.map((row) => {
    const id = readOptionalString(row, "template_id") ?? readOptionalString(row, "id");
    if (!id) {
      throw new Error("template_id absent");
    }
    const meta = Q20_TEMPLATE_META[id];
    const mode = readOptionalString(row, "mode") ?? readOptionalString(row, "model_policy");
    return {
      id,
      version: readNumber(row, "version", 1),
      mode,
      status: readString(row, "status", "ready"),
      label: readOptionalString(row, "label") ?? meta?.label ?? id,
      summary: readOptionalString(row, "description") ?? meta?.summary ?? "Template guidé Q-20",
    };
  });
}

function decodeAutomations(value: unknown): AutomationRow[] {
  const rows = decodeRecordList(value, ["automations", "items"]);
  return rows.map((row) => {
    const id = readOptionalString(row, "automation_id") ?? readOptionalString(row, "id");
    if (!id) {
      throw new Error("automation_id absent");
    }
    const mode = readOptionalString(row, "mode") ?? readOptionalString(row, "model_policy");
    return {
      id,
      version: readNumber(row, "version", 1),
      mode,
      status: readString(row, "status", "draft"),
    };
  });
}

function modeBadge(mode: string | null): { label: string; className: string } {
  if (mode === "forbidden" || mode === "replay_forbidden") {
    return {
      label: "Replay sans modèle · model_policy=forbidden",
      className: "badge badge-success",
    };
  }
  if (mode === "allowed_bounded" || mode === "supervised") {
    return {
      label: "Supervision par blocs · allowed_bounded",
      className: "badge badge-attention",
    };
  }
  if (mode === "dev_workflow" || mode === "development") {
    return {
      label: "Workflow de développement · dépôt enregistré requis",
      className: "badge",
    };
  }
  return {
    label: mode ? `Mode non qualifié : ${mode}` : "Politique modèle non renseignée",
    className: "badge badge-unknown",
  };
}

export function AutomationsSpace({
  transport,
  projectId = null,
  showParityDrawer = true,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
  showParityDrawer?: boolean;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedTemplate, setSelectedTemplate] = useState("template.reconcile-csv");
  const [goalText, setGoalText] = useState("Rapprocher deux fichiers CSV sans appel modèle");
  const [csvPath, setCsvPath] = useState("data/input.csv");
  const [evalTarget, setEvalTarget] = useState<"fixture" | "test_service" | "live">("fixture");
  const [confirmRealTarget, setConfirmRealTarget] = useState(false);
  const [setupPreview, setSetupPreview] = useState<SetupPreviewState>({ status: "idle" });
  const [draftId] = useState(() => newUuid());
  const [automationId, setAutomationId] = useState<string | null>(null);
  const [setupDraftRevision, setSetupDraftRevision] = useState<number>(0);

  const queryRequest = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: {} }),
    [projectId],
  );
  const templatesRead = useIpcRead(
    transport,
    "ListGuidedTemplates",
    queryRequest,
    decodeTemplates,
    attempt,
  );
  const automationsRead = useIpcRead(
    transport,
    "SearchAutomations",
    queryRequest,
    decodeAutomations,
    attempt,
  );
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "CreateGuidedSetupDraft" && receipt.new_revision > 0) {
      setSetupDraftRevision(receipt.new_revision);
    }
    if (
      (operation === "ImportAutomationData" || operation === "CreateAutomationDraft") &&
      receipt.aggregate_id
    ) {
      setAutomationId(receipt.aggregate_id);
    }
    refresh();
  });

  const selectedTemplateRow =
    templatesRead.state === "ready"
      ? (templatesRead.data.find((tpl) => tpl.id === selectedTemplate) ?? null)
      : null;

  const isRealEvalTarget = evalTarget === "live" || evalTarget === "test_service";

  const inspectSetupPreview = async (): Promise<void> => {
    setSetupPreview({ status: "loading" });
    try {
      const response = await transport.executeQuery("GetSetupPreview", {
        project_id: projectId,
        payload: { draft_id: draftId, template_id: selectedTemplate },
      });
      setSetupPreview({ status: "ready", data: asRecord(response.result) });
    } catch (error) {
      const details = extractErrorDetails(error);
      setSetupPreview({
        status: "error",
        message: `Aperçu indisponible (${details.message})`,
      });
    }
  };

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Démarrage guidé Q-20 &amp; Procédures F019
          </h2>
          <p className="space-subtitle">
            Distinction explicite entre Replay sans modèle (<code>model_policy=forbidden</code>),
            Supervision par blocs (checkpoints bornés) et workflows de développement.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser catalogue
        </Button>
      </div>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Catalogue guidé Q-20">
          <h3>Catalogue guidé Q-20 (6 templates intégrés)</h3>
          <QueryStateView
            reading={templatesRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun template guidé retourné par le daemon."
            onRetry={refresh}
          >
            {(templates) => (
              <ul className="space-list">
                {templates.map((tpl) => {
                  const badge = modeBadge(tpl.mode);
                  return (
                    <li
                      key={tpl.id}
                      className="space-list-row"
                      data-selected={selectedTemplate === tpl.id}
                    >
                      <div className="space-row-main">
                        <strong className="mono">{tpl.id}</strong>
                        <span>{tpl.label}</span>
                        <span className="space-muted">{tpl.summary}</span>
                      </div>
                      <div className="header-meta">
                        <span className={badge.className}>{badge.label}</span>
                        <span className="badge">{tpl.status}</span>
                        <Button
                          className="control-button"
                          aria-pressed={selectedTemplate === tpl.id}
                          onPress={() => {
                            setSelectedTemplate(tpl.id);
                          }}
                        >
                          Sélectionner
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </QueryStateView>

          <div className="space-form-grid">
            <label className="space-field">
              <span>Template sélectionné</span>
              <input
                className="control-input mono"
                value={selectedTemplate}
                onChange={(e) => {
                  setSelectedTemplate(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Objectif du setup guidé</span>
              <input
                className="control-input"
                value={goalText}
                onChange={(e) => {
                  setGoalText(e.currentTarget.value);
                }}
              />
            </label>
          </div>
          <div className="space-actions space-mt-3">
            <Button
              className="control-button control-button-primary"
              onPress={() => {
                const payload: Record<string, unknown> = {
                  template_id: selectedTemplate,
                  goal: goalText,
                };
                if (selectedTemplateRow?.mode) {
                  payload.mode = selectedTemplateRow.mode;
                }
                void cmd.submit("CreateGuidedSetupDraft", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: 0,
                  payload,
                });
              }}
            >
              Préparer le setup guidé
            </Button>
            <Button
              className="control-button"
              isDisabled={setupDraftRevision === 0}
              onPress={() => {
                void cmd.submit("ValidateGuidedSetup", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: setupDraftRevision,
                  payload: { template_id: selectedTemplate },
                });
              }}
            >
              Valider le setup
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                void inspectSetupPreview();
              }}
            >
              Lire l&apos;aperçu (GetSetupPreview)
            </Button>
            <Button
              className="control-button"
              isDisabled={setupDraftRevision === 0}
              onPress={() => {
                void cmd.submit("ApplyGuidedSetup", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: setupDraftRevision,
                  payload: { template_id: selectedTemplate },
                });
              }}
            >
              Appliquer sans StartRun implicite
            </Button>
          </div>

          <div className="space-mt-3" data-testid="setup-preview-panel" aria-live="polite">
            {setupPreview.status === "loading" ? (
              <p role="status" className="badge">
                Lecture de l&apos;aperçu GetSetupPreview…
              </p>
            ) : null}
            {setupPreview.status === "error" ? (
              <p className="badge badge-danger" role="alert">
                {setupPreview.message}
              </p>
            ) : null}
            {setupPreview.status === "ready" ? (
              <div className="space-receipt-card">
                <strong>Aperçu GetSetupPreview</strong>
                <pre className="mono space-code-preview">
                  {JSON.stringify(setupPreview.data, null, 2)}
                </pre>
              </div>
            ) : null}
          </div>
        </section>

        <section className="space-subcard" aria-label="Procédures F019, Replay et Supervision">
          <h3>Procédures F019, données CSV &amp; évaluation</h3>
          <QueryStateView
            reading={automationsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune procédure F019 enregistrée dans ce scope."
            onRetry={refresh}
          >
            {(automations) => (
              <ul className="space-list">
                {automations.map((item) => {
                  const badge = modeBadge(item.mode);
                  return (
                    <li
                      key={`${item.id}-${String(item.version)}`}
                      className="space-list-row"
                      data-selected={automationId === item.id}
                    >
                      <div className="space-row-main">
                        <strong className="mono">
                          {item.id} v{String(item.version)}
                        </strong>
                        <span className={badge.className}>{badge.label}</span>
                      </div>
                      <span className="badge">{item.status}</span>
                    </li>
                  );
                })}
              </ul>
            )}
          </QueryStateView>

          <div className="space-form-grid">
            <label className="space-field">
              <span>Source données CSV (project_file)</span>
              <input
                className="control-input mono"
                value={csvPath}
                onChange={(e) => {
                  setCsvPath(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Cible d&apos;évaluation</span>
              <select
                className="control-input"
                value={evalTarget}
                onChange={(e) => {
                  const v = e.currentTarget.value;
                  if (v === "fixture" || v === "test_service" || v === "live") {
                    setEvalTarget(v);
                    setConfirmRealTarget(false);
                  }
                }}
              >
                <option value="fixture">fixture (dry-run déterministe)</option>
                <option value="test_service">test_service (cible de test réelle)</option>
                <option value="live">live (effets réels explicites)</option>
              </select>
            </label>
          </div>

          {isRealEvalTarget ? (
            <div className="space-warning-box space-mt-2" role="alert">
              <span>
                Attention : la cible <code>{evalTarget}</code> peut exécuter de véritables effets
                externes ; elle n&apos;est pas un dry-run sans effet.
              </span>
              <label className="space-checkbox">
                <input
                  type="checkbox"
                  checked={confirmRealTarget}
                  onChange={(e) => {
                    setConfirmRealTarget(e.currentTarget.checked);
                  }}
                />
                <span>Confirmer l&apos;évaluation sur cible réelle</span>
              </label>
            </div>
          ) : null}

          <div className="space-actions space-mt-3">
            <Button
              className="control-button"
              isDisabled={!projectId || !csvPath.trim()}
              onPress={() => {
                if (!projectId) {
                  return;
                }
                void cmd.submit("ImportAutomationData", {
                  projectId,
                  aggregateId: newUuid(),
                  expectedRevision: 0,
                  payload: { source: { kind: "project_file", path: csvPath.trim() } },
                });
              }}
            >
              Importer données CSV
            </Button>
            <Button
              className="control-button"
              isDisabled={!projectId || (isRealEvalTarget && !confirmRealTarget)}
              onPress={() => {
                if (!projectId) {
                  return;
                }
                void cmd.submit("EvaluateAutomationDraft", {
                  projectId,
                  aggregateId: automationId ?? draftId,
                  expectedRevision: 1,
                  payload: {
                    target: evalTarget,
                    dry_run: !isRealEvalTarget,
                    explicit_real_target_confirmed: isRealEvalTarget ? confirmRealTarget : false,
                  },
                });
              }}
            >
              {isRealEvalTarget
                ? "Lancer l'évaluation sur cible réelle (effets explicites)"
                : "Lancer l'évaluation dry-run"}
            </Button>
            <Button
              className="control-button"
              isDisabled={!projectId || !automationId}
              onPress={() => {
                if (!projectId || !automationId) {
                  return;
                }
                void cmd.submit("PublishAutomationVersion", {
                  projectId,
                  aggregateId: automationId,
                  expectedRevision: 1,
                  payload: {},
                });
              }}
            >
              Publier la version
            </Button>
            <Button
              className="control-button"
              isDisabled={!projectId}
              onPress={() => {
                if (!projectId) {
                  return;
                }
                void cmd.submit("AcceptStep", {
                  projectId,
                  aggregateId: automationId ?? draftId,
                  expectedRevision: 2,
                  payload: { reason: "AUTOMATION_HUMAN_STEP_REQUIRED résolu par l'utilisateur" },
                });
              }}
            >
              Reprendre après étape humaine (AcceptStep)
            </Button>
          </div>
        </section>
      </div>

      <CommandFeedbackBox
        state={cmd.state}
        testId="automations-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      {showParityDrawer ? (
        <ParityOperationDrawer
          spaceId="workflows"
          transport={transport}
          projectId={projectId}
          defaultAggregateId={automationId ?? draftId}
        />
      ) : null}
    </section>
  );
}
