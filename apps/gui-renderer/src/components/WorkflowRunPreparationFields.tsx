// SPDX-License-Identifier: Apache-2.0

import { type SubmitEvent, useCallback, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { list, number, record, text } from "../ipc/projections";
import type { GuiQueryInput, OperationName, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { UUID_PATTERN } from "../ipc/uuid";
import { SmartField, type SmartFieldOption } from "./SmartField";
import { PublishedWorkflowGraph } from "./workflows/PublishedWorkflowGraph";
import { workflowLabel, workflowStateLabel } from "./workflows/workflowGraphModel";

const DIGEST_PATTERN = "sha256:[0-9a-f]{64}";
const DIGEST = new RegExp(`^${DIGEST_PATTERN}$`, "u");
const UUID = new RegExp(`^${UUID_PATTERN}$`, "u");
const MAX_VERSION = 4_294_967_295;
const PAGE_SIZE = 100;
const TERMINAL_STATES = ["succeeded", "failed", "cancelled"];

export type AutomationRunSource = {
  id: string;
  version: number;
  digest: string;
  mode: "replay" | "supervised";
  dataRevisionRef: string;
  workflowVersionId: string;
  workflowDigest: string;
  label: string;
};

export type Preparation = {
  workflowId: string;
  version: number;
  digest: string;
  missionId: string;
  scope: string;
  reason: string;
  predecessor: string;
  inputs?: Record<string, unknown>;
  published?: { id: string; label: string; missionRevision: number };
};

function parseRunInputs(
  raw: string,
): { value: Record<string, unknown> | undefined } | { error: string } {
  const trimmed = raw.trim();
  if (!trimmed) return { value: undefined };
  try {
    const check = { unsafeNumber: false };
    const parsed: unknown = JSON.parse(trimmed, (_key: string, value: unknown) => {
      if (
        typeof value === "number" &&
        (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value)))
      ) {
        check.unsafeNumber = true;
      }
      return value;
    });
    if (check.unsafeNumber) {
      return {
        error: "Nombre JSON non représentable. Écrivez les grands identifiants entre guillemets.",
      };
    }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return { error: 'Les données d’entrée doivent être un objet JSON (ex. {"items": []}).' };
    }
    return { value: parsed as Record<string, unknown> };
  } catch {
    return { error: "JSON des données d’entrée invalide." };
  }
}

type Choice = SmartFieldOption & { value: string; label: string };
type Workflow = Choice & { workflowId: string; version: number; digest: string };
type Mission = Choice & { revision: number };
type CatalogRow<T> = (value: Record<string, unknown>, index: number) => T | null;

const referenceFields = [
  { name: "workflow", label: "Identifiant du workflow" },
  { name: "version", label: "Numéro de version" },
  { name: "definition", label: "Empreinte de la définition", pattern: DIGEST_PATTERN },
  { name: "mission", label: "Identifiant de la mission", pattern: UUID_PATTERN },
  { name: "scope", label: "Empreinte du manifeste de portée", pattern: DIGEST_PATTERN },
  {
    name: "predecessor",
    label: "Run prédécesseur (facultatif)",
    pattern: UUID_PATTERN,
    optional: true,
  },
  { name: "reason", label: "Motif de sélection" },
];

function workflowRow(item: Record<string, unknown>): Workflow | null {
  if (item.status !== "published") return null;
  const workflowId = text(item.workflow_id);
  const version = number(item.version);
  const digest = text(item.digest);
  const name = UUID.test(workflowId) ? "Workflow publié" : workflowLabel(workflowId);
  if (!DIGEST.test(digest) || version < 1 || version > MAX_VERSION) return null;
  return {
    value: text(item.workflow_version_id),
    label: `${name} · v${String(version)}`,
    keywords: [workflowId, text(item.workflow_version_id)],
    workflowId,
    version,
    digest,
  };
}

function missionRow(item: Record<string, unknown>, projectId: string): Mission | null {
  if (
    item.project_id !== projectId ||
    item.owner_kind !== "user" ||
    (item.state !== "active" && item.state !== "ready")
  )
    return null;
  const value = text(item.mission_id);
  const title = text(item.title);
  return {
    value,
    label: UUID.test(title) ? "Mission du projet" : title,
    keywords: [value],
    description: `${item.state === "active" ? "Mission active" : "Mission prête"} · ${value.slice(-8)}`,
    revision: number(item.revision),
  };
}

function disambiguate<T extends Choice>(choices: readonly T[]): T[] {
  const count = new Map<string, number>();
  for (const { label } of choices) count.set(label, (count.get(label) ?? 0) + 1);
  return choices.map((choice, index) =>
    (count.get(choice.label) ?? 0) > 1
      ? { ...choice, label: `${choice.label} · ${String(index + 1)}` }
      : choice,
  );
}

function useCatalog<T extends Choice>({
  operation,
  transport,
  projectId,
  enabled,
  readRow,
  visibility,
  verifyProject,
}: {
  operation: OperationName;
  transport: TransportAdapter;
  projectId: string;
  enabled: boolean;
  automationSource?: AutomationRunSource | undefined;
  readRow: CatalogRow<T>;
  visibility?: "published";
  verifyProject?: boolean;
}) {
  const [cursors, setCursors] = useState<readonly string[]>([]);
  const [attempt, setAttempt] = useState(0);
  const cursor = cursors.at(-1) ?? null;
  const request = useMemo<GuiQueryInput | null>(
    () =>
      enabled
        ? {
            project_id: projectId,
            payload: {
              page_size: PAGE_SIZE,
              ...(visibility ? { visibility } : {}),
              ...(cursor ? { opaque_cursor: cursor } : {}),
            },
          }
        : null,
    [enabled, projectId, visibility, cursor],
  );
  const decode = useCallback(
    (value: unknown) => {
      const page = record(value);
      if (verifyProject && page.project_id !== projectId) throw new Error("Catalogue hors projet.");
      const options = list(page.items).flatMap((raw, index) => {
        const row = readRow(record(raw), index);
        return row === null ? [] : [row];
      });
      return { options, next: typeof page.next_cursor === "string" ? page.next_cursor : null };
    },
    [projectId, readRow, verifyProject],
  );
  const read = useIpcRead(transport, operation, request, decode, attempt);
  const page = read.state === "ready" ? read.data : null;
  const next = page?.next;
  return {
    state: read.state,
    options: page?.options ?? [],
    complete: cursor === null && page !== null && page.next === null,
    previousPage:
      cursor === null
        ? null
        : () => {
            setCursors(cursors.slice(0, -1));
          },
    nextPage: next
      ? () => {
          setCursors([...cursors, next]);
        }
      : null,
    retry: () => {
      setAttempt((value) => value + 1);
    },
  };
}

function CatalogControls({
  state,
  previousPage,
  nextPage,
  retry,
  label,
}: {
  state: "loading" | "ready" | "error";
  previousPage: (() => void) | null;
  nextPage: (() => void) | null;
  retry: () => void;
  label: string;
}) {
  return (
    <>
      {state === "loading" ? (
        <p className="space-muted" role="status">
          Recherche · {label}…
        </p>
      ) : null}
      {state === "error" ? (
        <p className="space-empty-note" role="alert">
          Lecture impossible · {label}.
        </p>
      ) : null}
      {state === "error" || previousPage || nextPage ? (
        <div className="space-actions">
          {state === "error" ? (
            <Button className="control-button" onPress={retry}>
              Relire · {label}
            </Button>
          ) : null}
          {previousPage ? (
            <Button className="control-button" onPress={previousPage}>
              Page précédente · {label}
            </Button>
          ) : null}
          {nextPage ? (
            <Button className="control-button" onPress={nextPage}>
              Page suivante · {label}
            </Button>
          ) : null}
        </div>
      ) : null}
    </>
  );
}

function withSelection<T extends Choice>(options: readonly T[], selection: T | null): T[] {
  return disambiguate(
    selection && !options.some((row) => row.value === selection.value)
      ? [selection, ...options]
      : options,
  );
}

function useMissionScope(transport: TransportAdapter, projectId: string, mission: Mission | null) {
  const [attempt, setAttempt] = useState(0);
  const request = useMemo<GuiQueryInput | null>(
    () =>
      mission
        ? {
            project_id: projectId,
            payload: { aggregate_id: mission.value, event_type: "MissionAssigned", page_size: 5 },
          }
        : null,
    [projectId, mission],
  );
  const decode = useCallback(
    (value: unknown) => {
      // The daemon records the exact retained scope on a scoped assignment.
      // Match the present mission revision, since an older reference cannot prepare a new run.
      const assignment = list(record(value).items)
        .map(record)
        .find(
          (event) =>
            event.event_type === "MissionAssigned" &&
            event.project_id === projectId &&
            event.aggregate_id === mission?.value &&
            event.aggregate_revision === mission?.revision,
        );
      if (!assignment) return null;
      const scope = record(assignment.payload).scope_ref;
      return typeof scope === "string" && DIGEST.test(scope) ? scope : null;
    },
    [projectId, mission],
  );
  const read = useIpcRead(transport, "SearchEvents", request, decode, attempt);
  return {
    read,
    retry: () => {
      setAttempt((value) => value + 1);
    },
  };
}

function ExpertFields({
  defaults,
  inputsDraft,
  onInputsChange,
  submit,
}: {
  defaults: Readonly<Record<string, string>>;
  inputsDraft: string;
  onInputsChange: (text: string) => void;
  submit: (preparation: Preparation) => void;
}) {
  function prepare(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    const inputs = parseRunInputs(inputsDraft);
    if ("error" in inputs) return;
    const values = new FormData(event.currentTarget);
    const field = (name: string) => {
      const value = values.get(name);
      return typeof value === "string" ? value.trim() : "";
    };
    submit({
      workflowId: field("workflow"),
      version: Number(field("version")),
      digest: field("definition"),
      missionId: field("mission").toLowerCase(),
      scope: field("scope"),
      reason: field("reason"),
      predecessor: field("predecessor").toLowerCase(),
      ...(inputs.value ? { inputs: inputs.value } : {}),
    });
  }

  const parsed = parseRunInputs(inputsDraft);
  return (
    <form onSubmit={prepare}>
      <fieldset className="workflow-run-form workflow-run-create-fields">
        <legend>Références du run</legend>
        {referenceFields.map(({ name, label, pattern, optional }) => (
          <label className="workflow-run-field" key={name}>
            {label}
            <input
              className="control-input"
              name={name}
              defaultValue={defaults[name] ?? ""}
              {...(name === "version"
                ? { type: "number", min: 1, max: MAX_VERSION, step: 1 }
                : { pattern, autoComplete: "off", autoCapitalize: "none", spellCheck: false })}
              required={!optional}
            />
          </label>
        ))}
        <label className="workflow-run-field">
          Données d’entrée (JSON)
          <textarea
            className="control-input"
            value={inputsDraft}
            onChange={(event) => {
              onInputsChange(event.currentTarget.value);
            }}
          />
        </label>
        {"error" in parsed ? <p role="alert">{parsed.error}</p> : null}
        <Button
          className="control-button control-button-primary"
          type="submit"
          isDisabled={"error" in parsed}
        >
          Préparer le run
        </Button>
      </fieldset>
    </form>
  );
}

export function WorkflowRunPreparationFields({
  projectId,
  transport,
  enabled,
  submit,
  onPublishWorkflow,
  onOpenMissions,
  automationSource,
}: {
  projectId: string;
  transport: TransportAdapter;
  enabled: boolean;
  automationSource?: AutomationRunSource | undefined;
  submit: (preparation: Preparation) => void;
  onPublishWorkflow?: (() => void) | undefined;
  onOpenMissions?: (() => void) | undefined;
}) {
  const [expert, setExpert] = useState(false);
  const [selectedWorkflow, setSelectedWorkflow] = useState<Workflow | null>(null);
  const [selectedMission, setSelectedMission] = useState<Mission | null>(null);
  const [reasonDraft, setReasonDraft] = useState<string | null>(null);
  const [predecessor, setPredecessor] = useState<{ run: Choice; mission: string } | null>(null);
  const [choosePredecessor, setChoosePredecessor] = useState(false);
  const [showInputs, setShowInputs] = useState(false);
  const [inputsDraft, setInputsDraft] = useState("");
  const [showGraph, setShowGraph] = useState(false);
  const [expertDefaults, setExpertDefaults] = useState<Record<string, string>>({});
  const active = enabled && !expert;
  const readMission = useCallback(
    (item: Record<string, unknown>) => missionRow(item, projectId),
    [projectId],
  );
  const workflows = useCatalog({
    operation: "ListWorkflows",
    transport,
    projectId,
    enabled: active && !automationSource,
    readRow: workflowRow,
    visibility: "published",
  });
  const missions = useCatalog({
    operation: "ListMissions",
    transport,
    projectId,
    enabled: active,
    readRow: readMission,
  });
  const workflow = automationSource
    ? {
        value: automationSource.workflowVersionId,
        workflowId: automationSource.id,
        version: automationSource.version,
        digest: automationSource.workflowDigest,
        label: automationSource.label,
      }
    : (selectedWorkflow ??
      (workflows.complete && workflows.options.length === 1
        ? (workflows.options[0] ?? null)
        : null));
  const mission =
    selectedMission ??
    (missions.complete && missions.options.length === 1 ? (missions.options[0] ?? null) : null);
  const { read: scopeRead, retry: retryScope } = useMissionScope(
    transport,
    projectId,
    active ? mission : null,
  );
  const scope = scopeRead.state === "ready" ? scopeRead.data : null;
  const readRun = useCallback(
    (item: Record<string, unknown>, index: number): Choice | null => {
      if (item.mission_id !== mission?.value || !TERMINAL_STATES.includes(text(item.state)))
        return null;
      return {
        value: text(item.run_id),
        label: `Exécution ${String(index + 1)} · ${workflowStateLabel(text(item.state))}`,
      };
    },
    [mission?.value],
  );
  const runs = useCatalog({
    operation: "ListRuns",
    transport,
    projectId,
    enabled: active && choosePredecessor && mission !== null,
    readRow: readRun,
    verifyProject: true,
  });
  const linkedRun = predecessor?.mission === mission?.value ? (predecessor?.run ?? null) : null;
  const reason =
    reasonDraft ??
    (workflow && mission ? `Exécuter ${workflow.label} pour « ${mission.label} »` : "");
  const ready = workflow !== null && mission !== null && scope !== null;
  const catalogsReady =
    (Boolean(automationSource) || workflows.state === "ready") && missions.state === "ready";

  const parsedInputs = useMemo(() => parseRunInputs(inputsDraft), [inputsDraft]);
  const inputsError = "error" in parsedInputs ? parsedInputs.error : null;

  function prepare(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!active || !ready || !catalogsReady || !reason.trim() || "error" in parsedInputs) return;
    submit({
      workflowId: workflow.workflowId,
      version: workflow.version,
      digest: workflow.digest,
      missionId: mission.value,
      scope,
      reason: reason.trim(),
      predecessor: linkedRun?.value ?? "",
      ...(parsedInputs.value ? { inputs: parsedInputs.value } : {}),
      published: { id: workflow.value, label: workflow.label, missionRevision: mission.revision },
    });
  }

  return (
    <div className="workflow-run-preparation" hidden={!enabled}>
      {expert ? (
        <ExpertFields
          key={projectId}
          defaults={expertDefaults}
          inputsDraft={inputsDraft}
          onInputsChange={setInputsDraft}
          submit={submit}
        />
      ) : (
        <form className="space-form-stack" onSubmit={prepare}>
          <div className="space-form-grid">
            <div className="space-form-stack">
              {automationSource ? (
                <p>
                  <strong>{automationSource.label}</strong>
                  <br />
                  Données corrigées épinglées à cette exécution.
                </p>
              ) : (
                <>
                  <SmartField
                    label="Version publiée"
                    placeholder="Rechercher un workflow"
                    options={withSelection(workflows.options, workflow)}
                    value={workflow?.value ?? ""}
                    onValueChange={(value) => {
                      setSelectedWorkflow(
                        withSelection(workflows.options, workflow).find(
                          (item) => item.value === value,
                        ) ?? null,
                      );
                    }}
                    loading={workflows.state === "loading"}
                    required
                  />
                  <CatalogControls {...workflows} label="versions publiées" />
                  {workflows.complete && workflows.options.length === 0 ? (
                    <div>
                      <p className="space-empty-note">
                        Publiez une version du workflow dans ce projet.
                      </p>
                      {onPublishWorkflow ? (
                        <Button className="control-button" onPress={onPublishWorkflow}>
                          Ouvrir les brouillons
                        </Button>
                      ) : null}
                    </div>
                  ) : null}
                </>
              )}
            </div>
            <div className="space-form-stack">
              <SmartField
                label="Mission"
                placeholder="Rechercher une mission du projet"
                options={withSelection(missions.options, mission)}
                value={mission?.value ?? ""}
                onValueChange={(value) => {
                  setSelectedMission(
                    withSelection(missions.options, mission).find((item) => item.value === value) ??
                      null,
                  );
                  setPredecessor(null);
                  setChoosePredecessor(false);
                }}
                loading={missions.state === "loading"}
                required
              />
              <CatalogControls {...missions} label="missions" />
            </div>
          </div>
          {missions.complete && missions.options.length === 0 ? (
            <p className="space-empty-note">
              Affectez une mission avec un périmètre d’exécution dans ce projet.
            </p>
          ) : null}
          {mission ? (
            <div className="workflow-run-preparation-scope">
              {scopeRead.state === "loading" ? (
                <p role="status">Lecture du périmètre de la mission…</p>
              ) : null}
              {scopeRead.state === "error" ? (
                <div>
                  <p role="alert">Le périmètre de la mission est indisponible.</p>
                  <Button className="control-button" onPress={retryScope}>
                    Relire le périmètre
                  </Button>
                </div>
              ) : null}
              {scopeRead.state === "ready" && scope === null ? (
                <p className="space-empty-note">
                  Affectez une mission avec un périmètre pour préparer cette exécution.
                </p>
              ) : null}
              {scope !== null ? (
                <p role="status">
                  <strong>Périmètre de la mission repris</strong>
                  <span className="space-muted"> · Révision {mission.revision}</span>
                </p>
              ) : null}
            </div>
          ) : null}
          {onOpenMissions &&
          ((missions.complete && missions.options.length === 0) ||
            (mission !== null && scopeRead.state === "ready" && scope === null)) ? (
            <div>
              <Button className="control-button" onPress={onOpenMissions}>
                Ouvrir les missions
              </Button>
            </div>
          ) : null}
          <label className="workflow-run-field">
            Motif de sélection
            <textarea
              className="control-input"
              rows={2}
              value={reason}
              onChange={(event) => {
                setReasonDraft(event.target.value);
              }}
              required
            />
          </label>
          {workflow ? (
            <details
              onToggle={(event) => {
                setShowGraph(event.currentTarget.open);
              }}
            >
              <summary>Voir les étapes et leurs entrées</summary>
              {showGraph ? (
                <PublishedWorkflowGraph
                  transport={transport}
                  projectId={projectId}
                  versionId={workflow.value}
                  digest={workflow.digest}
                />
              ) : null}
            </details>
          ) : null}
          {mission && scope ? (
            <details
              key={mission.value}
              onToggle={(event) => {
                setChoosePredecessor(event.currentTarget.open);
              }}
            >
              <summary>
                {linkedRun
                  ? `Exécution précédente : ${linkedRun.label}`
                  : "Exécution précédente (facultatif)"}
              </summary>
              {choosePredecessor ? (
                <>
                  <SmartField
                    label="Exécution précédente"
                    options={withSelection(runs.options, linkedRun)}
                    value={linkedRun?.value ?? ""}
                    onValueChange={(value) => {
                      const option = withSelection(runs.options, linkedRun).find(
                        (row) => row.value === value,
                      );
                      setPredecessor(option ? { run: option, mission: mission.value } : null);
                    }}
                    loading={runs.state === "loading"}
                    emptyMessage="Aucune exécution terminée sur cette page."
                    clearable
                  />
                  <CatalogControls {...runs} label="exécutions précédentes" />
                </>
              ) : null}
            </details>
          ) : null}
          {!automationSource ? (
            <details
              data-testid="workflow-run-inputs-disclosure"
              open={showInputs}
              onToggle={(event) => {
                setShowInputs(event.currentTarget.open);
              }}
            >
              <summary>Données d’entrée (facultatif)</summary>
              <label className="workflow-run-field">
                Données d’entrée (JSON)
                <textarea
                  className="control-input"
                  data-testid="workflow-run-inputs-json"
                  rows={3}
                  spellCheck={false}
                  placeholder='{"items": ["lot-1", "lot-2"]}'
                  value={inputsDraft}
                  onChange={(event) => {
                    setInputsDraft(event.currentTarget.value);
                  }}
                />
              </label>
              {inputsError ? <p role="alert">{inputsError}</p> : null}
            </details>
          ) : null}
          <div className="space-actions">
            <Button
              className="control-button control-button-primary"
              type="submit"
              isDisabled={!ready || !catalogsReady || !reason.trim() || inputsError !== null}
            >
              Préparer l’exécution
            </Button>
          </div>
        </form>
      )}
      {!automationSource ? (
        <Button
          className="control-button"
          onPress={() => {
            if (!expert) {
              setExpertDefaults({
                workflow: workflow?.workflowId ?? "",
                version: workflow ? String(workflow.version) : "",
                definition: workflow?.digest ?? "",
                mission: mission?.value ?? "",
                scope: scope ?? "",
                predecessor: linkedRun?.value ?? "",
                reason,
              });
            }
            setExpert((value) => !value);
          }}
        >
          {expert ? "Retour à la préparation guidée" : "Mode avancé"}
        </Button>
      ) : null}
    </div>
  );
}
