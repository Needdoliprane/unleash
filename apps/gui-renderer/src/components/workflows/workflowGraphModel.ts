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
  ["approval_required", "Approbation requise"],
  ["authorizing", "Autorisation en cours"],
  ["authorized", "Autorisé"],
  ["denied", "Refusé"],
  ["preparing", "En préparation"],
  ["ready", "Prêt"],
  ["observed_success", "Succès observé"],
  ["observed_failure", "Échec observé"],
  ["outcome_unknown", "Issue inconnue"],
  ["dispatching", "Envoi en cours"],
  ["in_flight", "En cours"],
  ["cancel_requested", "Annulation demandée"],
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
  if (/^wv[-_.]auto[-_.]/iu.test(id)) {
    return /replay/iu.test(id)
      ? "Automatisation déterministe (replay)"
      : "Automatisation déterministe";
  }
  if (/^wv[-_.]qual[-_.]/iu.test(id)) return "Contrôle qualité système";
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
  progress?: Record<string, unknown>;
  technical?: Record<string, unknown>;
  observation?: { attempts?: number; workers: number; actions: number; instances: number };
};

export type WorkflowGraphEdge = {
  from: string;
  to: string;
  label: string;
  loop?: boolean;
  bindings?: readonly { input: string; path: string }[];
};

export type WorkflowGraphData = {
  nodes: readonly WorkflowGraphNode[];
  edges: readonly WorkflowGraphEdge[];
  fromDefinition?: true;
  availableResults?: readonly string[];
  truncated?: boolean;
};

type Segment = { exits: string[]; right: number; height: number };
type Child = { path: string; node: unknown; label: string };
type ResultProducer = { id: string; scope: string; completedAt: number };
type ResultConsumer = {
  id: string;
  scope: string;
  visitedAt: number;
  inputs: Record<string, unknown>;
};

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

function resultSource(value: unknown): { producer: string; path: string } | undefined {
  const binding = asOptionalRecord(value);
  const path = binding?.path;
  if (binding?.source !== "path" || typeof path !== "string" || !path.startsWith("/results/"))
    return undefined;
  const producer = path.split("/", 4)[2];
  // Node identifiers cannot contain JSON Pointer escapes. Field selectors may contain them.
  if (
    !producer ||
    producer.length > 128 ||
    /^[a-z0-9]+(?:[._-][a-z0-9]+)*$/u.exec(producer)?.[0] !== producer ||
    /~(?![01])/u.test(path) ||
    (path.length > 1024 && Array.from(path).length > 1024)
  )
    return undefined;
  return { producer, path };
}

function visibleProducer(
  consumer: ResultConsumer,
  producer: ResultProducer | null | undefined,
): producer is ResultProducer {
  return (
    !!producer &&
    producer.completedAt <= consumer.visitedAt &&
    consumer.scope.startsWith(producer.scope)
  );
}

function declaredDataLinks(
  consumers: readonly ResultConsumer[],
  producers: ReadonlyMap<string, ResultProducer | null>,
): WorkflowGraphEdge[] {
  const edges: WorkflowGraphEdge[] = [];
  for (const consumer of consumers) {
    const byProducer = new Map<string, { input: string; path: string }[]>();
    for (const [input, value] of Object.entries(consumer.inputs)) {
      const source = resultSource(value);
      if (!source) continue;
      const producer = producers.get(source.producer);
      if (!visibleProducer(consumer, producer)) continue;
      const binding = { input, path: source.path };
      const bindings = byProducer.get(producer.id);
      if (bindings) bindings.push(binding);
      else byProducer.set(producer.id, [binding]);
    }
    for (const [from, bindings] of byProducer) {
      edges.push({ from, to: consumer.id, label: "Données", bindings });
    }
  }
  return edges;
}

export function buildWorkflowGraph(
  document: unknown,
  state = "draft",
  selectedPath?: string | null,
): WorkflowGraphData | null {
  const definition = asOptionalRecord(document);
  const body = asOptionalRecord(definition?.body);
  if (!definition || !body) return null;
  const nodes: WorkflowGraphNode[] = [];
  const edges: WorkflowGraphEdge[] = [];
  const coverage = { truncated: false };
  const stops: string[] = [];
  const producers = new Map<string, ResultProducer | null>();
  const consumers: ResultConsumer[] = [];

  function visit(
    child: Child,
    column: number,
    row: number,
    depth: number,
    incoming: string[],
    scope: string,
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
    const inputs = nodeInputs(node);
    if (kind === "action") consumers.push({ id, scope, visitedAt: nodes.length, inputs });
    const producer = { id, scope, completedAt: Number.POSITIVE_INFINITY };
    if (reference) producers.set(reference, producers.has(reference) ? null : producer);
    nodes.push({
      id,
      column,
      row,
      kind,
      state,
      label: reference ? workflowLabel(reference) : workflowNodeKinds[kind],
      inputs,
      ...(asOptionalRecord(node.outputs) ? { outputs: asOptionalRecord(node.outputs) ?? {} } : {}),
      technical: { ...technical, chemin: child.path },
    });
    for (const from of incoming) edges.push({ from, to: id, label: child.label });
    const children = astChildren(node, id);
    if (kind === "fail") stops.push(id);
    const continuation = kind !== "fail" ? [id] : [];
    function finish(segment: Segment) {
      if (kind !== "unknown" && segment.exits.length > 0) producer.completedAt = nodes.length;
      return segment;
    }
    if (children.length === 0) return finish({ exits: continuation, right: column, height: 1 });
    if (kind === "sequence" || kind === "loop") {
      let segment = { exits: continuation, right: column, height: 1 };
      for (const [index, next] of children.entries()) {
        if (segment.exits.length === 0) break;
        const previousHeight = segment.height;
        // A sequence is transparent. Body and after_batch are distinct lexical scopes.
        const childScope = kind === "loop" ? `${next.path}/` : scope;
        segment = visit(next, segment.right + 1, row, depth + 1, segment.exits, childScope);
        segment.height = Math.max(previousHeight, segment.height);
        if (kind === "loop" && index === children.length - 1) {
          const label = next.label === "Après le lot" ? "Lot suivant" : "Itération suivante";
          for (const from of segment.exits) {
            if (from !== id) edges.push({ from, to: id, label, loop: true });
          }
        }
      }
      return finish(kind === "loop" ? { ...segment, exits: [id] } : segment);
    }
    let right = column;
    let height = 0;
    const exits: string[] = [];
    for (const branch of children) {
      const segment = visit(
        branch,
        column + 1,
        row + height,
        depth + 1,
        continuation,
        `${branch.path}/`,
      );
      right = Math.max(right, segment.right);
      height += segment.height;
      exits.push(...segment.exits);
    }
    return finish({ exits, right, height });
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
  const result = visit({ path: "/body", node: body, label: "Début" }, 1, 0, 0, ["input"], "");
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
  const consumer = selectedPath ? consumers.find((entry) => entry.id === selectedPath) : null;
  return {
    nodes,
    edges: [...edges, ...declaredDataLinks(consumers, producers)],
    ...(consumer
      ? {
          availableResults: [...producers].flatMap(([name, producer]) =>
            visibleProducer(consumer, producer) ? [name] : [],
          ),
        }
      : {}),
    fromDefinition: true,
    truncated: coverage.truncated,
  };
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
    const stepId = readOptionalString(cursor, "step_id");
    if (!stepId) continue;
    const loopId = readOptionalString(cursor, "loop_id");
    const id = loopId ? `${stepId}/loop/${loopId}` : stepId;
    nodes.push({
      id,
      label: loopId ? `Traitement par ligne · ${loopId}` : "Traitement par ligne",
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
  const stepsByDefinition = new Map<string, typeof steps>();
  for (const step of steps) {
    const id = step.definition_node_id;
    if (typeof id !== "string" || !id) continue;
    const instances = stepsByDefinition.get(id);
    if (instances) instances.push(step);
    else stepsByDefinition.set(id, [step]);
  }
  const terminal = asOptionalRecord(run.terminal_observation);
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
      const definitionId = node.technical?.id;
      if (typeof definitionId !== "string" || !definitionId) return definition;
      const nodeTerminal = terminal?.definition_node_id === definitionId ? terminal : null;
      const technical = {
        ...node.technical,
        ...(nodeTerminal ? { terminal_observation: nodeTerminal } : {}),
      };
      const instances = stepsByDefinition.get(definitionId) ?? [];
      if (!instances.length) {
        const exactActions = actions.filter((action) => action.definition_node_id === definitionId);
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
              ...technical,
              instances: [],
              workers: exactWorkers,
              actions: exactActions,
            },
          };
        }
        return nodeTerminal
          ? {
              ...definition,
              state: readString(nodeTerminal, "state", readString(run, "state")),
              technical,
            }
          : definition;
      }
      const identities = new Set(instances.map((step) => step.step_id));
      const relatedWorkers = workers.filter((worker) => identities.has(worker.step_id));
      // Une étape de replay peut porter tout un sous-arbre. La feuille identifiée
      // par le daemon possède son observation, même si le step_id est partagé.
      const relatedActions = actions.filter(
        (action) =>
          identities.has(action.step_id) &&
          (action.definition_node_id == null || action.definition_node_id === definitionId),
      );
      const relatedCursors = cursors.filter((cursor) => identities.has(cursor.step_id));
      const cursor = relatedCursors.length === 1 ? relatedCursors[0] : undefined;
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
          ...technical,
          instances,
          workers: relatedWorkers,
          actions: relatedActions,
          cursors: relatedCursors,
        },
        ...(cursor
          ? {
              progress: {
                "Éléments traités": cursor.next_index,
                "Éléments au total": cursor.item_count,
              },
            }
          : {}),
      };
    }),
  };
}
