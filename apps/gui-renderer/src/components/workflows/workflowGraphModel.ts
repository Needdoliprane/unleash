// SPDX-License-Identifier: Apache-2.0

import {
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  readOptionalString,
  readString,
} from "../../spaces/shared";

export type WorkflowNodeKind =
  | "input"
  | "task"
  | "action"
  | "sequence"
  | "parallel"
  | "choice"
  | "loop"
  | "decision"
  | "output"
  | "fail"
  | "run"
  | "unknown";

export const workflowNodeKinds: Record<WorkflowNodeKind, string> = {
  input: "Entrée",
  task: "Étape agent",
  action: "Action",
  sequence: "Séquence",
  parallel: "Branches parallèles",
  choice: "Condition",
  loop: "Boucle",
  decision: "Décision",
  output: "Sortie",
  fail: "Arrêt déclaré",
  run: "Exécution",
  unknown: "Étape",
};

const stateLabels: ReadonlyMap<string, string> = new Map([
  ["prepared", "Prêt"],
  ["multiple", "États multiples"],
  ["awaiting_decision", "Décision requise"],
  ["waiting_evidence", "Preuve attendue"],
  ["queued", "En file"],
  ["waiting", "En attente"],
  ["running", "En cours"],
  ["paused", "En pause"],
  ["blocked", "Bloqué"],
  ["cancelling", "Annulation en cours"],
  ["cancelled", "Annulé"],
  ["succeeded", "Terminé"],
  ["completed", "Terminé"],
  ["ended", "Terminé"],
  ["failed", "En erreur"],
  ["awaiting_approval", "En attente d’approbation"],
  ["approval_pending", "En attente d’approbation"],
  ["waiting_approval", "En attente d’approbation"],
  ["awaiting_human", "En attente d’une intervention"],
  ["preparing", "En préparation"],
  ["ready", "Prêt"],
  ["observed_success", "Succès observé"],
  ["observed_failure", "Échec observé"],
  ["outcome_unknown", "Issue inconnue"],
  ["dispatching", "Envoi en cours"],
  ["draft", "Brouillon"],
  ["valid", "Vérifié"],
  ["published", "Publié"],
  ["deprecated", "Déprécié"],
  ["revoked", "Révoqué"],
]);

const leafLabels: ReadonlyMap<string, string> = new Map([
  ["project:new", "Créer un projet"],
  ["goal:new", "Créer un objectif"],
  ["mission:new", "Créer une mission"],
  ["create_run_from_published_source", "Préparer l’exécution"],
  ["start_run", "Démarrer sur demande"],
  ["acquire_csv_inputs", "Charger les entrées CSV"],
  ["acquire_invoice_sources", "Charger les factures"],
  ["acquire_invoice_batch", "Charger les factures"],
  ["invoice_date_classification_pipeline", "Classer les factures par date"],
  ["extract_invoice_dates", "Lire les dates de facture"],
  ["sort_invoices_by_date", "Trier les factures par date"],
  ["verify_sorted_invoices", "Vérifier l’ordre des dates"],
  ["table_row_counting_pipeline", "Compter les lignes des tableaux"],
  ["discover_tables", "Rechercher les tableaux"],
  ["count_each_table", "Parcourir les tableaux"],
  ["count_table_rows", "Compter les lignes"],
  ["summarize_table_counts", "Résumer le comptage du lot"],
  ["render_row_count_summary", "Produire le rapport de comptage"],
  ["reconcile_csv_tables", "Rapprocher les tableaux CSV"],
  ["verify_output", "Vérifier le résultat"],
]);

export function workflowLabel(id: string): string {
  if (/^wf\.intent\./u.test(id)) return "Workflow créé depuis un objectif";
  const cleaned = id.replace(/[._-]+/g, " ").trim();
  return leafLabels.get(id) ?? cleaned.charAt(0).toUpperCase() + cleaned.slice(1);
}

export function workflowStateLabel(state: string): string {
  return stateLabels.get(state) ?? workflowLabel(state);
}

export type WorkflowGraphNode = {
  id: string;
  label: string;
  kind: WorkflowNodeKind;
  column: number;
  row: number;
  state?: string;
  inputs?: Record<string, unknown>;
  outputs?: Record<string, unknown>;
  technical?: Record<string, unknown>;
  observation?: { attempts?: number; workers: number; actions: number; instances: number };
};

export type WorkflowGraphEdge = {
  from: string;
  to: string;
  label: string;
  loop?: boolean;
};

export type WorkflowGraphData = {
  nodes: readonly WorkflowGraphNode[];
  edges: readonly WorkflowGraphEdge[];
  truncated?: boolean;
};

type Segment = { exits: string[]; right: number; height: number };
type Child = { path: string; node: unknown; label: string };

export function parseWorkflowSource(source: string): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(source);
    return asOptionalRecord(value);
  } catch {
    return null;
  }
}

function astKind(node: Record<string, unknown>): WorkflowNodeKind {
  switch (node.kind) {
    case "task":
      return node.task_type === "leader_decision" ? "decision" : "task";
    case "action":
    case "sequence":
    case "parallel":
    case "choice":
    case "fail":
      return node.kind;
    case "for_each":
    case "repeat":
      return "loop";
    default:
      return "unknown";
  }
}

function astChildren(node: Record<string, unknown>, path: string): Child[] {
  if (node.kind === "sequence" || node.kind === "parallel") {
    const key = node.kind === "sequence" ? "steps" : "branches";
    const children = node[key];
    return Array.isArray(children)
      ? children.map((child: unknown, index) => ({
          node: child,
          path: `${path}/${key}/${String(index)}`,
          label: node.kind === "parallel" ? `Branche ${String(index + 1)}` : "Puis",
        }))
      : [];
  }
  if (node.kind === "choice") {
    const cases = Array.isArray(node.cases) ? node.cases : [];
    return [
      ...cases.map((entry: unknown, index) => ({
        node: asOptionalRecord(entry)?.then,
        path: `${path}/cases/${String(index)}/then`,
        label: `Condition ${String(index + 1)}`,
      })),
      { node: node.otherwise, path: `${path}/otherwise`, label: "Sinon" },
    ].filter((branch) => asOptionalRecord(branch.node) !== null);
  }
  if (node.kind === "repeat" || node.kind === "for_each") {
    return [
      {
        node: node.body,
        path: `${path}/body`,
        label: node.kind === "for_each" ? "Par élément" : "Répéter",
      },
      { node: node.after_batch, path: `${path}/after_batch`, label: "Après le lot" },
    ].filter((child) => child.node !== undefined && child.node !== null);
  }
  return [];
}

function nodeInputs(node: Record<string, unknown>): Record<string, unknown> {
  const inputs = asOptionalRecord(node.inputs) ?? {};
  if (node.kind === "for_each") {
    return {
      Collection: node.items ?? node.items_path,
      "Éléments par lot": node.batch_size ?? "Non renseigné",
    };
  }
  if (node.kind === "task" && typeof node.binding === "string") {
    return { Rôle: node.binding, ...inputs };
  }
  return inputs;
}

export function buildWorkflowGraph(document: unknown, state = "draft"): WorkflowGraphData | null {
  const definition = asOptionalRecord(document);
  const body = asOptionalRecord(definition?.body);
  if (!definition || !body) return null;
  const nodes: WorkflowGraphNode[] = [];
  const edges: WorkflowGraphEdge[] = [];
  const coverage = { truncated: false };
  const stops: string[] = [];

  function visit(
    child: Child,
    column: number,
    row: number,
    depth: number,
    incoming: string[],
  ): Segment {
    const node = asOptionalRecord(child.node);
    if (!node) return { exits: incoming, right: column - 1, height: 1 };
    if (depth > 64 || nodes.length >= 1000) {
      coverage.truncated = true;
      return { exits: incoming, right: column - 1, height: 1 };
    }
    const reference = readString(node, "id");
    const containers = new Set(["steps", "branches", "cases", "otherwise", "body", "after_batch"]);
    const technical = Object.fromEntries(
      Object.entries(node).filter(([key]) => !containers.has(key)),
    );
    if (node.kind === "choice" && Array.isArray(node.cases)) {
      technical.conditions = node.cases.map(
        (entry: unknown) => asOptionalRecord(entry)?.when ?? null,
      );
    }
    const kind = astKind(node);
    const id = child.path;
    nodes.push({
      id,
      column,
      row,
      kind,
      state,
      label: reference ? workflowLabel(reference) : workflowNodeKinds[kind],
      inputs: nodeInputs(node),
      ...(asOptionalRecord(node.outputs) ? { outputs: asOptionalRecord(node.outputs) ?? {} } : {}),
      technical: { ...technical, chemin: child.path },
    });
    for (const from of incoming) edges.push({ from, to: id, label: child.label });
    const children = astChildren(node, id);
    if (kind === "fail") stops.push(id);
    const continuation = kind !== "fail" ? [id] : [];
    if (children.length === 0) return { exits: continuation, right: column, height: 1 };
    if (kind === "sequence" || kind === "loop") {
      let segment = { exits: continuation, right: column, height: 1 };
      for (const [index, next] of children.entries()) {
        if (segment.exits.length === 0) break;
        const previousHeight = segment.height;
        segment = visit(next, segment.right + 1, row, depth + 1, segment.exits);
        segment.height = Math.max(previousHeight, segment.height);
        if (kind === "loop" && index === children.length - 1) {
          const label = next.label === "Après le lot" ? "Lot suivant" : "Itération suivante";
          for (const from of segment.exits) {
            if (from !== id) edges.push({ from, to: id, label, loop: true });
          }
        }
      }
      return kind === "loop" ? { ...segment, exits: [id] } : segment;
    }
    let right = column;
    let height = 0;
    const exits: string[] = [];
    for (const branch of children) {
      const segment = visit(branch, column + 1, row + height, depth + 1, continuation);
      right = Math.max(right, segment.right);
      height += segment.height;
      exits.push(...segment.exits);
    }
    return { exits, right, height };
  }

  nodes.push({
    id: "input",
    label: "Entrées du workflow",
    kind: "input",
    column: 0,
    row: 0,
    inputs: asOptionalRecord(definition.bindings) ?? {},
    technical: {
      workflow_id: definition.workflow_id,
      schema_version: definition.schema_version,
      version: definition.version,
    },
  });
  const result = visit({ path: "/body", node: body, label: "Début" }, 1, 0, 0, ["input"]);
  if (!coverage.truncated) {
    nodes.push({
      id: "output",
      label: "Résultat attendu",
      kind: "output",
      column: result.right + 1,
      row: 0,
      outputs: asOptionalRecord(definition.completion) ?? {},
    });
    for (const from of result.exits) edges.push({ from, to: "output", label: "Fin de parcours" });
    for (const from of stops) edges.push({ from, to: "output", label: "Arrêt déclaré" });
  }
  return { nodes, edges, truncated: coverage.truncated };
}

export function setupWorkflowGraph(
  template: string,
  goal: string,
  selectedSources: readonly string[],
  plannedSteps: readonly string[],
): WorkflowGraphData {
  const steps: Array<Pick<WorkflowGraphNode, "label" | "kind" | "inputs" | "technical">> = [
    { label: "Données choisies", kind: "input", inputs: { Sources: selectedSources } },
    { label: template, kind: "sequence", inputs: { Objectif: goal } },
    ...plannedSteps.map<Pick<WorkflowGraphNode, "label" | "kind" | "technical">>((step) => ({
      label: workflowLabel(step),
      kind: step === "start_run" ? "output" : "action",
      technical: { étape: step },
    })),
  ];
  return {
    nodes: steps.map((step, index) => ({ ...step, id: String(index), row: 0, column: index })),
    edges: steps.slice(1).map((_, index) => ({
      from: String(index),
      to: String(index + 1),
      label: "Préparation",
    })),
  };
}

export function buildRunObservationGraph(snapshot: unknown): WorkflowGraphData {
  const run = asRecord(snapshot);
  const workers = decodeRecordList(Array.isArray(run.replay_workers) ? run.replay_workers : [], []);
  const actions = decodeRecordList(Array.isArray(run.replay_actions) ? run.replay_actions : [], []);
  const cursors = decodeRecordList(
    Array.isArray(run.for_each_cursors) ? run.for_each_cursors : [],
    [],
  );
  const automation = asOptionalRecord(run.automation) ?? {};
  const nodes: WorkflowGraphNode[] = [
    {
      id: "run",
      label: "Exécution",
      kind: "run",
      column: 0,
      row: 0,
      state: readString(run, "state"),
      inputs: {
        Mission: run.mission_id ? "Mission enregistrée" : "Non renseignée",
        ...(automation.data_revision_id ? { Données: "Révision de données engagée" } : {}),
      },
      technical: {
        run_id: run.run_id,
        revision: run.revision,
        mission_id: run.mission_id,
        definition_hash: run.definition_hash,
        workflow_version_id: run.workflow_version_id,
        data_revision_id: automation.data_revision_id,
      },
    },
  ];
  const edges: WorkflowGraphEdge[] = [];
  const workerRows = new Map<string, number>();
  let row = 0;
  for (const [index, worker] of workers.entries()) {
    const id = readOptionalString(worker, "replay_worker_id");
    if (!id) continue;
    const label = `Traitement ${String(index + 1)}`;
    nodes.push({
      id,
      label,
      kind: "task",
      column: 1,
      row,
      state: readString(worker, "state"),
      technical: worker,
    });
    edges.push({ from: "run", to: id, label: "Travail confié" });
    workerRows.set(id, row);
    row += 1;
  }
  const actionColumns = new Map<string, number>();
  for (const action of actions) {
    const id = readOptionalString(action, "action_id");
    if (!id) continue;
    const workerId = readString(action, "replay_worker_id");
    const workerRow = workerRows.get(workerId);
    const column = workerRow === undefined ? 1 : (actionColumns.get(workerId) ?? 2);
    nodes.push({
      id,
      label: workflowLabel(readString(action, "action_type", "Action")),
      kind: "action",
      column,
      row: workerRow ?? row++,
      state: readString(action, "state"),
      technical: action,
    });
    if (workerRow !== undefined) actionColumns.set(workerId, column + 1);
    edges.push({
      from: workerRow === undefined ? "run" : workerId,
      to: id,
      label: "Action enregistrée",
    });
  }
  for (const cursor of cursors) {
    const id = readOptionalString(cursor, "step_id");
    if (!id) continue;
    nodes.push({
      id,
      label: "Traitement par ligne",
      kind: "loop",
      column: 1,
      row: row++,
      outputs: { Traitées: cursor.next_index, Total: cursor.item_count },
      technical: cursor,
    });
    edges.push({ from: "run", to: id, label: "Avancement enregistré" });
  }
  return { nodes, edges };
}

/** Joins only identities supplied by the daemon. Unobserved steps keep no runtime state. */
export function overlayRunObservations(
  graph: WorkflowGraphData,
  snapshot: unknown,
): WorkflowGraphData {
  const run = asRecord(snapshot);
  const steps = decodeRecordList(Array.isArray(run.steps) ? run.steps : [], []);
  const workers = decodeRecordList(Array.isArray(run.replay_workers) ? run.replay_workers : [], []);
  const actions = decodeRecordList(Array.isArray(run.replay_actions) ? run.replay_actions : [], []);
  const cursors = decodeRecordList(
    Array.isArray(run.for_each_cursors) ? run.for_each_cursors : [],
    [],
  );
  return {
    ...graph,
    nodes: graph.nodes.map((node) => {
      const definition = { ...node };
      delete definition.state;
      if (node.kind === "input")
        return {
          ...definition,
          state: readString(run, "state"),
          technical: {
            ...node.technical,
            run_id: run.run_id,
            run_revision: run.revision,
          },
        };
      if (node.kind === "output") return definition;
      const instances = steps.filter((step) => step.definition_node_id === node.technical?.id);
      if (!instances.length) {
        const exactActions = actions.filter(
          (action) => action.definition_node_id === node.technical?.id,
        );
        if (exactActions.length) {
          const workerIds = new Set(exactActions.map((action) => action.replay_worker_id));
          const exactWorkers = workers.filter((worker) => workerIds.has(worker.replay_worker_id));
          const states = [...new Set(exactActions.map((action) => readString(action, "state")))];
          return {
            ...definition,
            state: states.length === 1 ? (states[0] ?? "") : "multiple",
            observation: {
              workers: exactWorkers.length,
              actions: exactActions.length,
              instances: 0,
            },
            technical: {
              ...node.technical,
              instances: [],
              workers: exactWorkers,
              actions: exactActions,
            },
          };
        }
        const terminal = asOptionalRecord(run.terminal_observation);
        return terminal && terminal.definition_node_id === node.technical?.id
          ? {
              ...definition,
              state: readString(terminal, "state", readString(run, "state")),
              technical: { ...node.technical, terminal_observation: terminal },
            }
          : definition;
      }
      const identities = new Set(instances.map((step) => step.step_id));
      const relatedWorkers = workers.filter((worker) => identities.has(worker.step_id));
      const relatedActions = actions.filter((action) => identities.has(action.step_id));
      const relatedCursors = cursors.filter((cursor) => identities.has(cursor.step_id));
      const states = [...new Set(instances.map((step) => readString(step, "state")))];
      const attempts = instances.reduce(
        (maximum, step) =>
          Math.max(maximum, typeof step.step_attempt === "number" ? step.step_attempt : 0),
        0,
      );
      return {
        ...definition,
        state: states.length === 1 ? (states[0] ?? "") : "multiple",
        observation: {
          attempts,
          workers: relatedWorkers.length,
          actions: relatedActions.length,
          instances: instances.length,
        },
        technical: {
          ...node.technical,
          instances,
          workers: relatedWorkers,
          actions: relatedActions,
          cursors: relatedCursors,
        },
        outputs: {
          ...node.outputs,
          ...(relatedCursors.length === 1
            ? {
                "Éléments traités": relatedCursors[0]?.next_index,
                "Éléments au total": relatedCursors[0]?.item_count,
              }
            : {}),
        },
      };
    }),
  };
}
