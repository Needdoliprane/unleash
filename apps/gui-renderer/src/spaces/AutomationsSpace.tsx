// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  asRecord,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type TemplateRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string;
  readonly status: string;
  readonly label: string;
  readonly summary: string;
};

type AutomationRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string;
  readonly status: string;
};

const Q20_TEMPLATE_META: Readonly<Record<string, { label: string; summary: string }>> = {
  "template.reconcile-csv": {
    label: "Rapprocher deux exports CSV (recommandé par défaut)",
    summary: "model_policy=forbidden · sans dépôt ni agent · complétion mécanique",
  },
  "template.replay-rows": {
    label: "Rejouer une procédure publiée ligne par ligne",
    summary: "model_policy=forbidden · profil v1.2 for_each · runtime navigateur si requis",
  },
  "template.supervised-report": {
    label: "Rapport avec supervision par blocs",
    summary: "Supervision par blocs (allowed_bounded) · max 1 appel / 1 USD · fournisseur actif",
  },
  "template.learn-browser": {
    label: "Apprendre une procédure navigateur (LearnAutomation)",
    summary: "Supervision par blocs (allowed_bounded) · budget conception 2 USD · runtime",
  },
  "template.dev-merge-only": {
    label: "Développer puis intégrer (workflow.merge-only)",
    summary: "Supervision par blocs · dépôt enregistré requis",
  },
  "template.dev-feature": {
    label: "Feature parallèle et intégration décidée (workflow.feature)",
    summary: "Supervision par blocs · dépôt enregistré requis",
  },
};

function decodeTemplates(value: unknown): TemplateRow[] {
  const rows = decodeRecordList(value, ["templates", "items"]);
  return rows.map((row) => {
    const id = readString(row, "template_id", readString(row, "id"));
    if (!id) {
      throw new Error("template_id absent");
    }
    const meta = Q20_TEMPLATE_META[id];
    return {
      id,
      version: readNumber(row, "version", 1),
      mode: readString(row, "mode", "forbidden"),
      status: readString(row, "status", "ready"),
      label: meta?.label ?? id,
      summary: meta?.summary ?? readString(row, "description", "Template guidé Q-20"),
    };
  });
}

function decodeAutomations(value: unknown): AutomationRow[] {
  const rows = decodeRecordList(value, ["automations", "items"]);
  return rows.map((row) => {
    const id = readString(row, "automation_id", readString(row, "id"));
    if (!id) {
      throw new Error("automation_id absent");
    }
    return {
      id,
      version: readNumber(row, "version", 1),
      mode: readString(row, "mode", "forbidden"),
      status: readString(row, "status", "draft"),
    };
  });
}

function modeBadge(mode: string): { label: string; className: string } {
  if (mode === "forbidden" || mode === "replay_forbidden") {
    return {
      label: "Replay sans modèle · model_policy=forbidden",
      className: "badge badge-success",
    };
  }
  return {
    label: "Supervision par blocs · allowed_bounded",
    className: "badge badge-attention",
  };
}

export function AutomationsSpace({
  transport,
  projectId = null,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedTemplate, setSelectedTemplate] = useState("template.reconcile-csv");
  const [goalText, setGoalText] = useState("Rapprocher deux fichiers CSV sans appel modèle");
  const [csvPath, setCsvPath] = useState("data/input.csv");
  const [evalTarget, setEvalTarget] = useState<"fixture" | "test" | "live">("fixture");
  const [draftId] = useState(() => newUuid());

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
  const cmd = useSpaceCommand(transport, refresh);

  const effectiveProject = projectId ?? DEFAULT_PROJECT_UUID;

  const inspectSetupPreview = async (): Promise<void> => {
    try {
      const response = await transport.executeQuery("GetSetupPreview", {
        project_id: projectId,
        payload: { draft_id: draftId, template_id: selectedTemplate },
      });
      asRecord(response.result);
    } catch {
      // L'aperçu reste purement consultatif.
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
            Distinction explicite entre Replay sans modèle (<code>model_policy=forbidden</code>) et
            Supervision par blocs (checkpoints bornés et reprise humaine).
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
                    <li key={tpl.id} className="space-list-row">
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
          <div className="space-actions">
            <Button
              className="control-button control-button-primary"
              onPress={() => {
                void cmd.submit("CreateGuidedSetupDraft", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: 0,
                  payload: {
                    template_id: selectedTemplate,
                    goal: goalText,
                    mode:
                      selectedTemplate === "template.reconcile-csv" ||
                      selectedTemplate === "template.replay-rows"
                        ? "forbidden"
                        : "allowed_bounded",
                  },
                });
              }}
            >
              Préparer le setup guidé
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                void cmd.submit("ValidateGuidedSetup", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: 1,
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
              onPress={() => {
                void cmd.submit("ApplyGuidedSetup", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: 1,
                  payload: { template_id: selectedTemplate },
                });
              }}
            >
              Appliquer sans StartRun implicite
            </Button>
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
                    <li key={`${item.id}-${String(item.version)}`} className="space-list-row">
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
                  if (v === "fixture" || v === "test" || v === "live") {
                    setEvalTarget(v);
                  }
                }}
              >
                <option value="fixture">fixture (dry-run déterministe)</option>
                <option value="test">test (cible d&apos;essai annoncée)</option>
                <option value="live">live (effets réels explicites)</option>
              </select>
            </label>
          </div>

          <div className="space-actions">
            <Button
              className="control-button"
              onPress={() => {
                void cmd.submit("ImportAutomationData", {
                  projectId: effectiveProject,
                  aggregateId: DEFAULT_AGGREGATE_UUID,
                  expectedRevision: 0,
                  payload: { source_kind: "project_file", path: csvPath },
                });
              }}
            >
              Importer données CSV
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                void cmd.submit("EvaluateAutomationDraft", {
                  projectId: effectiveProject,
                  aggregateId: DEFAULT_AGGREGATE_UUID,
                  expectedRevision: 1,
                  payload: { target: evalTarget, dry_run: evalTarget === "fixture" },
                });
              }}
            >
              Évaluation dry-run
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                void cmd.submit("PublishAutomationVersion", {
                  projectId: effectiveProject,
                  aggregateId: DEFAULT_AGGREGATE_UUID,
                  expectedRevision: 1,
                  payload: {},
                });
              }}
            >
              Publier la version
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                void cmd.submit("AcceptStep", {
                  projectId: effectiveProject,
                  aggregateId: DEFAULT_AGGREGATE_UUID,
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

      <ParityOperationDrawer spaceId="workflows" transport={transport} projectId={projectId} />
    </section>
  );
}
