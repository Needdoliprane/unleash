// SPDX-License-Identifier: Apache-2.0

import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import {
  ArrowDown,
  ArrowUp,
  ChevronRight,
  Copy,
  CopyPlus,
  Download,
  PlayCircle,
  Search,
  Upload,
} from "lucide-react";
import { downloadJsonFile, sanitizeFilenameSegment } from "../../utils/markdownExport";
import { readString } from "../../spaces/shared";
import { workflowNodeAt, type WorkflowDocument } from "./visualWorkflowEditorModel";
import {
  duplicateWorkflowStepAtPath,
  flattenWorkflowSteps,
  moveWorkflowStepAtPath,
  parseImportedWorkflowJson,
  summarizeWorkflowScale,
  type FlatWorkflowStep,
  type WorkflowFilterKind,
} from "./workflowTierPresets";

export type DryRunDiagnosticView = {
  readonly code: string;
  readonly severity: string;
  readonly pointer: string;
  readonly message: string;
  readonly suggestion: string | null;
};

export type DryRunValidationView = {
  readonly status: "valid" | "invalid";
  readonly validationReportId: string;
  readonly normalizedDigest: string | null;
  readonly diagnostics: readonly DryRunDiagnosticView[];
};

const KIND_LABELS: Readonly<Record<string, string>> = {
  action: "Action",
  task: "Étape agent",
  choice: "Condition",
  parallel: "Parallèle",
  for_each: "Boucle",
  repeat: "Répétition",
  fail: "Arrêt",
  sequence: "Séquence",
};

const FILTER_OPTIONS: readonly { readonly id: WorkflowFilterKind; readonly label: string }[] = [
  { id: "all", label: "Tous" },
  { id: "action", label: "Action" },
  { id: "choice", label: "Condition" },
  { id: "parallel", label: "Parallèle" },
  { id: "loop", label: "Boucle" },
];

const StepWorkbenchRow = memo(function StepWorkbenchRow({
  step,
  index,
  expanded,
  disabled,
  onToggle,
  onDuplicate,
  onMove,
  onSelectOnGraph,
}: {
  readonly step: FlatWorkflowStep;
  readonly index: number;
  readonly expanded: boolean;
  readonly disabled: boolean;
  readonly onToggle: (path: string) => void;
  readonly onDuplicate: (path: string) => void;
  readonly onMove: (path: string, direction: -1 | 1) => void;
  readonly onSelectOnGraph?: ((path: string) => void) | undefined;
}) {
  const bodyId = useId();
  const kindLabel = KIND_LABELS[step.kind] ?? step.kind;

  return (
    <li
      className="wf-workbench-step-card"
      data-testid={`workbench-step-row-${step.id}`}
      data-expanded={expanded ? "true" : "false"}
    >
      <div className="wf-workbench-step-head">
        <button
          type="button"
          className="wf-workbench-step-toggle"
          data-testid={`step-toggle-${step.id}`}
          aria-expanded={expanded}
          aria-controls={bodyId}
          onClick={() => {
            onToggle(step.path);
          }}
        >
          <ChevronRight
            size={15}
            strokeWidth={2}
            className="wf-workbench-chevron"
            aria-hidden="true"
          />
          <span className="wf-workbench-step-index">{String(index + 1)}</span>
          <span className="wf-workbench-step-title">
            <strong>{step.label}</strong>
            <small>{step.summary}</small>
          </span>
          <span className="badge wf-workbench-kind-badge">{kindLabel}</span>
        </button>
        <div
          className="wf-workbench-step-actions"
          role="group"
          aria-label={`Actions ${step.label}`}
        >
          <Button
            className="control-button wf-step-action-btn"
            data-testid={`step-duplicate-${step.id}`}
            aria-label={`Dupliquer ${step.label}`}
            isDisabled={disabled || !step.canDuplicate}
            onPress={() => {
              onDuplicate(step.path);
            }}
          >
            <Copy size={13} strokeWidth={1.85} aria-hidden="true" />
            <span>Dupliquer</span>
          </Button>
          <Button
            className="control-button wf-step-action-btn"
            data-testid={`step-move-up-${step.id}`}
            aria-label={`Monter ${step.label}`}
            isDisabled={disabled || !step.canMoveUp}
            onPress={() => {
              onMove(step.path, -1);
            }}
          >
            <ArrowUp size={13} strokeWidth={1.85} aria-hidden="true" />
            <span>Monter</span>
          </Button>
          <Button
            className="control-button wf-step-action-btn"
            data-testid={`step-move-down-${step.id}`}
            aria-label={`Descendre ${step.label}`}
            isDisabled={disabled || !step.canMoveDown}
            onPress={() => {
              onMove(step.path, 1);
            }}
          >
            <ArrowDown size={13} strokeWidth={1.85} aria-hidden="true" />
            <span>Descendre</span>
          </Button>
        </div>
      </div>
      <div id={bodyId} className="wf-workbench-step-body" hidden={!expanded}>
        <dl className="wf-workbench-step-meta">
          <div>
            <dt>Identifiant</dt>
            <dd className="mono">{step.id}</dd>
          </div>
          <div>
            <dt>Emplacement</dt>
            <dd className="mono">{step.path}</dd>
          </div>
          {step.operationId ? (
            <div>
              <dt>Opération</dt>
              <dd className="mono">{step.operationId}</dd>
            </div>
          ) : null}
          {step.timeoutSeconds !== null ? (
            <div>
              <dt>Délai / tentatives</dt>
              <dd>
                {String(step.timeoutSeconds)} s · {String(step.maxAttempts ?? 1)} essai(s)
              </dd>
            </div>
          ) : null}
        </dl>
        {onSelectOnGraph ? (
          <Button
            className="control-button"
            onPress={() => {
              onSelectOnGraph(step.path);
            }}
          >
            Sélectionner sur le graphe
          </Button>
        ) : null}
      </div>
    </li>
  );
});

export const WorkflowScaleWorkbench = memo(function WorkflowScaleWorkbench({
  definition,
  sourceText,
  onUpdateDocument,
  onCloneWorkflow,
  onImportWorkflowJson,
  onDryRun,
  onSelectStepOnGraph,
  dryRunReport,
  dryRunPending = false,
  dryRunVisible = false,
  validationStatusLabel,
  disabled = false,
  canEditProject = true,
  catalogReady = true,
}: {
  readonly definition: WorkflowDocument | null;
  readonly sourceText: string;
  readonly onUpdateDocument: (nextDoc: WorkflowDocument, notice?: string) => void;
  readonly onCloneWorkflow: () => void;
  readonly onImportWorkflowJson: (formattedJson: string) => void;
  readonly onDryRun: () => void;
  readonly onSelectStepOnGraph?: (path: string) => void;
  readonly dryRunReport: DryRunValidationView | null;
  readonly dryRunPending?: boolean;
  readonly dryRunVisible?: boolean;
  readonly validationStatusLabel: string;
  readonly disabled?: boolean;
  readonly canEditProject?: boolean;
  readonly catalogReady?: boolean;
}) {
  const [searchTerm, setSearchTerm] = useState("");
  const [filterKind, setFilterKind] = useState<WorkflowFilterKind>("all");
  const [defaultExpanded, setDefaultExpanded] = useState(false);
  const [manualExpanded, setManualExpanded] = useState<ReadonlyMap<string, boolean>>(new Map());
  const importEpoch = useRef(0);
  useEffect(() => {
    return () => {
      importEpoch.current += 1;
    };
  }, []);
  const [importOpen, setImportOpen] = useState(false);
  const [importText, setImportText] = useState("");
  const [importError, setImportError] = useState<string | null>(null);
  const [stepNotice, setStepNotice] = useState<string | null>(null);

  const summary = useMemo(() => summarizeWorkflowScale(definition), [definition]);
  const allSteps = useMemo(() => flattenWorkflowSteps(definition), [definition]);

  // L’emplacement change au déplacement. Un brouillon à identifiants ambigus garde ses clés de position.
  const keyByPath = useMemo(() => {
    const seen = new Set<string>();
    const repeated = new Set<string>();
    for (const entry of allSteps) {
      if (seen.has(entry.id)) repeated.add(entry.id);
      seen.add(entry.id);
    }
    return new Map(
      allSteps.map((step) => [step.path, repeated.has(step.id) ? step.path : step.id]),
    );
  }, [allSteps]);

  const categoryCounts = useMemo(() => {
    const counts: Record<WorkflowFilterKind, number> = {
      all: allSteps.length,
      action: 0,
      choice: 0,
      parallel: 0,
      loop: 0,
    };
    for (const step of allSteps) {
      if (step.filterCategory !== "other") {
        counts[step.filterCategory] += 1;
      }
    }
    return counts;
  }, [allSteps]);

  const filteredSteps = useMemo(() => {
    const needle = searchTerm.trim().toLocaleLowerCase();
    return allSteps.filter((step) => {
      if (filterKind !== "all" && step.filterCategory !== filterKind) {
        return false;
      }
      if (!needle) return true;
      return (
        step.label.toLocaleLowerCase().includes(needle) ||
        step.id.toLocaleLowerCase().includes(needle) ||
        (step.operationId?.toLocaleLowerCase().includes(needle) ?? false) ||
        step.summary.toLocaleLowerCase().includes(needle)
      );
    });
  }, [allSteps, filterKind, searchTerm]);

  const allVisibleExpanded = useMemo(
    () =>
      filteredSteps.length > 0 &&
      filteredSteps.every(
        (step) => manualExpanded.get(keyByPath.get(step.path) ?? step.path) ?? defaultExpanded,
      ),
    [defaultExpanded, filteredSteps, manualExpanded, keyByPath],
  );

  const handleToggleStep = useCallback(
    (path: string) => {
      const id = keyByPath.get(path) ?? path;
      setManualExpanded((prev) => new Map(prev).set(id, !(prev.get(id) ?? defaultExpanded)));
    },
    [defaultExpanded, keyByPath],
  );

  const handleDuplicateStep = useCallback(
    (path: string) => {
      if (!definition) return;
      const result = duplicateWorkflowStepAtPath(definition, path);
      if (!result) return;
      onUpdateDocument(result.document, "Étape dupliquée dans le brouillon.");
      setStepNotice("Étape dupliquée. Enregistrez ou lancez un Dry-Run pour revalider.");
      const copy = workflowNodeAt(result.document, result.insertedPath);
      const id = readString(copy ?? {}, "id", result.insertedPath);
      setManualExpanded((prev) => new Map(prev).set(id, true));
    },
    [definition, onUpdateDocument],
  );

  const handleMoveStep = useCallback(
    (path: string, direction: -1 | 1) => {
      if (!definition) return;
      const result = moveWorkflowStepAtPath(definition, path, direction);
      if (!result) return;
      onUpdateDocument(result.document, "Ordre des étapes mis à jour.");
      setStepNotice(direction < 0 ? "Étape déplacée vers le haut." : "Étape déplacée vers le bas.");
    },
    [definition, onUpdateDocument],
  );

  const workflowTitle = readString(definition ?? {}, "name", "Workflow");

  function handleExportJson() {
    const slug = sanitizeFilenameSegment(workflowTitle, "workflow");
    const content = definition ? JSON.stringify(definition, null, 2) : sourceText;
    if (!downloadJsonFile(`unleash-workflow-${slug}.json`, content)) {
      setStepNotice("Impossible de télécharger le fichier JSON. Réessayez.");
      return;
    }
    setStepNotice(`Export JSON déclenché pour « ${workflowTitle} ».`);
  }

  function handleApplyImport() {
    if (disabled || !canEditProject || !catalogReady) return;
    const parsed = parseImportedWorkflowJson(importText);
    if (!parsed.ok) {
      setImportError(parsed.error);
      return;
    }
    importEpoch.current += 1;
    setImportError(null);
    setImportOpen(false);
    setImportText("");
    onImportWorkflowJson(parsed.formattedJson);
    setStepNotice("JSON chargé dans l’éditeur. Consultez le résultat de la commande.");
  }

  return (
    <section
      className="wf-scale-workbench"
      aria-label="Synthèse, simulation et explorateur d’étapes"
      data-testid="workflow-scale-workbench"
    >
      <div className="wf-scale-summary" data-testid="workflow-scale-summary">
        <div className="wf-scale-metric">
          <span className="wf-scale-metric-label">Étapes</span>
          <strong>
            {String(summary.actionSteps)} actions ({String(summary.totalSteps)} nœuds)
          </strong>
        </div>
        <div className="wf-scale-metric">
          <span className="wf-scale-metric-label">Branches parallèles</span>
          <strong>
            {String(summary.parallelBranches)} ({String(summary.parallelGroups)} bloc
            {summary.parallelGroups > 1 ? "s" : ""})
          </strong>
        </div>
        <div className="wf-scale-metric">
          <span className="wf-scale-metric-label">Conditions / Boucles</span>
          <strong>
            {String(summary.choiceCount)} / {String(summary.loopCount)}
          </strong>
        </div>
        <div className="wf-scale-metric">
          <span className="wf-scale-metric-label">Budget &amp; Politique</span>
          <strong>
            {summary.modelPolicyLabel} · {String(summary.maxLlmCalls)} appels / {summary.maxCostUsd}
          </strong>
        </div>
        <div className="wf-scale-metric">
          <span className="wf-scale-metric-label">Validation</span>
          <strong data-testid="workflow-scale-validation-status">{validationStatusLabel}</strong>
        </div>
      </div>

      <div className="wf-scale-toolbar">
        <Button
          className="control-button control-button-primary"
          data-testid="workflow-dry-run-button"
          isDisabled={disabled || !canEditProject}
          isPending={dryRunPending}
          onPress={onDryRun}
        >
          <PlayCircle size={15} strokeWidth={1.85} aria-hidden="true" />
          <span>Simuler (Dry-Run)</span>
        </Button>
        <Button
          className="control-button"
          data-testid="workflow-clone-button"
          isDisabled={disabled || !canEditProject || !catalogReady}
          onPress={onCloneWorkflow}
        >
          <CopyPlus size={14} strokeWidth={1.85} aria-hidden="true" />
          <span>Cloner ce workflow</span>
        </Button>
        <Button
          className="control-button"
          data-testid="workflow-export-json"
          onPress={handleExportJson}
        >
          <Download size={14} strokeWidth={1.85} aria-hidden="true" />
          <span>Exporter JSON</span>
        </Button>
        <Button
          className="control-button"
          data-testid="workflow-import-json-toggle"
          aria-expanded={importOpen}
          isDisabled={disabled || !canEditProject || !catalogReady}
          onPress={() => {
            importEpoch.current += 1;
            setImportOpen((open) => !open);
            setImportError(null);
          }}
        >
          <Upload size={14} strokeWidth={1.85} aria-hidden="true" />
          <span>Importer JSON</span>
        </Button>
      </div>

      {importOpen ? (
        <div className="wf-import-panel" data-testid="workflow-import-panel">
          <label className="space-field">
            <span>Importer une définition workflow JSON (`unleash.workflow.v1.2`)</span>
            <textarea
              className="control-input mono"
              data-testid="workflow-import-textarea"
              rows={5}
              value={importText}
              placeholder='{"schema_version": "unleash.workflow.v1.2", ...}'
              onChange={(event) => {
                importEpoch.current += 1;
                setImportText(event.currentTarget.value);
                setImportError(null);
              }}
            />
          </label>
          <div className="space-actions">
            <label className="control-button wf-file-upload-label">
              <span>Charger un fichier .json</span>
              <input
                type="file"
                accept=".json,application/json"
                className="sr-only"
                onChange={(event) => {
                  const file = event.currentTarget.files?.[0];
                  if (!file) return;
                  const epoch = ++importEpoch.current;
                  void file.text().then(
                    (content) => {
                      if (epoch !== importEpoch.current) return;
                      setImportText(content);
                      setImportError(null);
                    },
                    () => {
                      if (epoch === importEpoch.current) {
                        setImportError("Lecture du fichier impossible.");
                      }
                    },
                  );
                }}
              />
            </label>
            <Button
              className="control-button control-button-primary"
              data-testid="workflow-import-submit"
              isDisabled={disabled || !canEditProject || !catalogReady}
              onPress={handleApplyImport}
            >
              Importer et valider
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                importEpoch.current += 1;
                setImportOpen(false);
                setImportError(null);
              }}
            >
              Annuler
            </Button>
          </div>
          {importError ? (
            <p className="space-error-box" role="alert" data-testid="workflow-import-error">
              {importError}
            </p>
          ) : null}
        </div>
      ) : null}

      {dryRunVisible && dryRunReport ? (
        <section
          className={
            dryRunReport.status === "valid"
              ? "wf-dry-run-card wf-dry-run-valid"
              : "wf-dry-run-card wf-dry-run-invalid"
          }
          aria-label="Résultat de simulation pré-exécution (Dry-Run)"
          data-testid="workflow-dry-run-card"
        >
          <div className="wf-dry-run-header">
            <strong>
              Simulation pré-exécution (Dry-Run) :{" "}
              {dryRunReport.status === "valid"
                ? "Prêt pour exécution (aucun run réel consommé)"
                : "Correctifs requis avant exécution"}
            </strong>
            <span className="badge">{dryRunReport.status === "valid" ? "Valide" : "Invalide"}</span>
          </div>
          <dl className="wf-dry-run-grid">
            <div>
              <dt>Étapes évaluées</dt>
              <dd>
                {String(summary.actionSteps)} actions · {String(summary.parallelBranches)} branches
                parallèles · {String(summary.loopCount)} boucle(s)
              </dd>
            </div>
            <div>
              <dt>Politique &amp; Plafonds</dt>
              <dd>
                {summary.modelPolicyLabel} · {String(summary.maxLlmCalls)} appels ·{" "}
                {String(summary.maxOutputTokens)} jetons · {summary.maxCostUsd} ·{" "}
                {String(summary.maxDurationSeconds)} s
              </dd>
            </div>
            <div>
              <dt>Garde-fous actifs</dt>
              <dd>
                {summary.modelPolicy === "forbidden"
                  ? "Replay sans appel modèle · Budget strict · GuardPort fail-closed"
                  : "Appels modèles bornés · Budget strict · GuardPort & approbation v1.1"}
              </dd>
            </div>
            <div>
              <dt>Étapes déclarées (tous chemins)</dt>
              <dd>
                {summary.criticalPathLabels.slice(0, 5).join(" · ")}
                {summary.criticalPathLabels.length > 5
                  ? ` · … · ${summary.criticalPathLabels[summary.criticalPathLabels.length - 1] ?? ""}`
                  : ""}
              </dd>
            </div>
          </dl>
          {dryRunReport.diagnostics.length > 0 ? (
            <ul className="space-list space-mt-1">
              {dryRunReport.diagnostics.map((diag, idx) => (
                <li key={`${diag.code}-${String(idx)}`}>
                  <strong>{diag.message}</strong>
                  {diag.pointer ? (
                    <p className="space-muted mono">
                      {diag.pointer} · {diag.code}
                    </p>
                  ) : null}
                  {diag.suggestion ? <p className="space-muted">{diag.suggestion}</p> : null}
                </li>
              ))}
            </ul>
          ) : null}
        </section>
      ) : null}

      <div className="wf-step-explorer" data-testid="workflow-step-explorer">
        <div className="wf-step-explorer-controls">
          <label className="wf-step-search-field">
            <span className="sr-only">Rechercher une étape</span>
            <Search size={15} strokeWidth={1.85} aria-hidden="true" />
            <input
              type="search"
              className="control-input"
              data-testid="workflow-step-search"
              value={searchTerm}
              placeholder="Filtrer par nom, ID ou opération…"
              onChange={(event) => {
                setSearchTerm(event.currentTarget.value);
              }}
            />
          </label>
          <div className="wf-step-filter-group" role="group" aria-label="Filtrer par type d’étape">
            {FILTER_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                className={
                  filterKind === opt.id ? "wf-filter-chip wf-filter-chip-active" : "wf-filter-chip"
                }
                aria-pressed={filterKind === opt.id}
                data-testid={`workflow-filter-${opt.id}`}
                onClick={() => {
                  setFilterKind(opt.id);
                }}
              >
                {opt.label} ({String(categoryCounts[opt.id])})
              </button>
            ))}
          </div>
          <div className="wf-step-collapse-group">
            <Button
              className="control-button"
              data-testid="workflow-collapse-all"
              aria-expanded={false}
              isDisabled={filteredSteps.length === 0}
              onPress={() => {
                setDefaultExpanded(false);
                setManualExpanded(new Map());
              }}
            >
              Tout replier
            </Button>
            <Button
              className="control-button"
              data-testid="workflow-expand-all"
              aria-expanded={allVisibleExpanded}
              isDisabled={filteredSteps.length === 0}
              onPress={() => {
                setDefaultExpanded(true);
                setManualExpanded(new Map());
              }}
            >
              Tout déplier
            </Button>
          </div>
        </div>

        {stepNotice ? (
          <p className="space-muted" role="status" data-testid="workflow-workbench-notice">
            {stepNotice}
          </p>
        ) : null}

        {filteredSteps.length === 0 ? (
          <p className="space-muted">Aucune étape ne correspond à ce filtre.</p>
        ) : (
          <ul className="wf-workbench-step-list" data-testid="workflow-step-list">
            {filteredSteps.map((step, idx) => (
              <StepWorkbenchRow
                key={keyByPath.get(step.path) ?? step.path}
                step={step}
                index={idx}
                expanded={
                  manualExpanded.get(keyByPath.get(step.path) ?? step.path) ?? defaultExpanded
                }
                disabled={disabled}
                onToggle={handleToggleStep}
                onDuplicate={handleDuplicateStep}
                onMove={handleMoveStep}
                onSelectOnGraph={onSelectStepOnGraph}
              />
            ))}
          </ul>
        )}
      </div>
    </section>
  );
});
