// SPDX-License-Identifier: Apache-2.0
import { asOptionalRecord, readNumber, readOptionalString, readString } from "../../spaces/shared";

export type WorkflowDocument = Record<string, unknown>;

const actionExecutionLabels: ReadonlyMap<string, string> = new Map([
  ["qualified_local_replay", "Exécution locale qualifiée"],
  ["publication_only", "Publication seulement"],
  ["unavailable", "Exécution indisponible"],
]);

export type WorkflowActionOption = {
  id: string;
  version: number;
  executionLabel: string;
  unavailableReason: string | null;
};

export function decodeWorkflowActionCatalogue(value: unknown): WorkflowActionOption[] {
  const rows = asOptionalRecord(value)?.action_catalogue;
  if (!Array.isArray(rows)) return [];
  const operations = new Map<string, WorkflowActionOption>();
  for (const raw of rows) {
    const entry = asOptionalRecord(raw);
    if (!entry) continue;
    const id = readString(entry, "operation_id");
    const version = readNumber(entry, "operation_version", 0);
    if (!id || !Number.isSafeInteger(version) || version < 1) continue;
    const support = readString(entry, "execution_support");
    operations.set(`${id}@${String(version)}`, {
      id,
      version,
      executionLabel: actionExecutionLabels.get(support) ?? "Exécution non renseignée",
      unavailableReason:
        support === "unavailable" ? readOptionalString(entry, "unavailable_reason") : null,
    });
  }
  return [...operations.values()];
}

const placeholderMessages = {
  path: "Définissez la suite de ce chemin.",
  branch: "Définissez ce chemin.",
  batch: "Définissez le traitement après chaque lot.",
} as const;

export function workflowDraftPlaceholder(id: string, type: keyof typeof placeholderMessages) {
  return { id, kind: "fail", code: "REVIEW_REQUIRED", message: placeholderMessages[type] };
}

export function isWorkflowDraftPlaceholder(node: WorkflowDocument | null): boolean {
  return (
    node?.kind === "fail" &&
    node.code === "REVIEW_REQUIRED" &&
    Object.values(placeholderMessages).some((message) => message === node.message)
  );
}

function parts(path: string): string[] {
  return path.startsWith("/body")
    ? path
        .slice(1)
        .split("/")
        .map((key) => key.replaceAll("~1", "/").replaceAll("~0", "~"))
    : [];
}

function at(value: unknown, keys: readonly string[]): unknown {
  let current = value;
  for (const key of keys) {
    if (Array.isArray(current)) current = current[Number(key)];
    else {
      const record = asOptionalRecord(current);
      current = record && Object.hasOwn(record, key) ? record[key] : undefined;
    }
  }
  return current;
}

export function workflowNodeAt(document: unknown, path: string): WorkflowDocument | null {
  const keys = parts(path);
  return keys.length > 0 ? asOptionalRecord(at(document, keys)) : null;
}

function replaceAt(value: unknown, keys: readonly string[], replacement: unknown): unknown {
  const key = keys[0];
  if (key === undefined) return replacement;
  if (Array.isArray(value)) {
    return value.map((child: unknown, index) =>
      String(index) === key ? replaceAt(child, keys.slice(1), replacement) : child,
    );
  }
  const record = asOptionalRecord(value);
  if (!record || !Object.hasOwn(record, key)) return value;
  return { ...record, [key]: replaceAt(record[key], keys.slice(1), replacement) };
}

// A task's inputs and a literal binding contain user data, never DSL references.
export function remapWorkflowReferences(
  value: unknown,
  ids: ReadonlyMap<string, string>,
  branchParents: ReadonlyMap<string, string>,
): unknown {
  if (Array.isArray(value))
    return value.map((child: unknown) => remapWorkflowReferences(child, ids, branchParents));
  const record = asOptionalRecord(value);
  if (!record || record.source === "literal") return value;
  return Object.fromEntries(
    Object.entries(record).map(([key, child]) => {
      if (key === "inputs" && record.kind === "task") return [key, child];
      if (
        key === "path" &&
        typeof child === "string" &&
        (record.source === "path" || typeof record.op === "string")
      ) {
        const parts = child.split("/");
        const [, root, id, outputs, branches, branch] = parts;
        if (id && (root === "results" || root === "items")) {
          parts[2] = ids.get(id) ?? id;
          if (
            root === "results" &&
            outputs === "outputs" &&
            branches === "branches" &&
            branch &&
            branchParents.get(branch) === id
          ) {
            parts[5] = ids.get(branch) ?? branch;
          }
        }
        return [key, parts.join("/")];
      }
      return [key, remapWorkflowReferences(child, ids, branchParents)];
    }),
  );
}

export function editWorkflowNode(
  document: WorkflowDocument,
  path: string,
  patch: WorkflowDocument,
): WorkflowDocument {
  const node = workflowNodeAt(document, path);
  if (!node) return document;
  const updated = replaceAt(document, parts(path), { ...node, ...patch }) as WorkflowDocument;
  const id = readString(node, "id");
  if (!id || typeof patch.id !== "string" || patch.id === id) return updated;
  const keys = parts(path);
  const parent =
    keys.at(-2) === "branches" ? asOptionalRecord(at(document, keys.slice(0, -2))) : null;
  const branchParents = new Map<string, string>();
  if (parent?.kind === "parallel" && typeof parent.id === "string")
    branchParents.set(id, parent.id);
  return remapWorkflowReferences(
    updated,
    new Map([[id, patch.id]]),
    branchParents,
  ) as WorkflowDocument;
}

export function nextWorkflowNodeId(document: WorkflowDocument, prefix = "step"): string {
  const ids = new Set<string>();
  const start = `${prefix}.`;
  function collect(value: unknown) {
    if (Array.isArray(value)) value.forEach(collect);
    const record = asOptionalRecord(value);
    if (!record) return;
    if (typeof record.id === "string" && record.id.startsWith(start)) {
      // Replacing a provisional leaf preserves its ID, while its new children keep the generated stem.
      const suffix = record.id.indexOf(".", start.length);
      ids.add(suffix === -1 ? record.id : record.id.slice(0, suffix));
    }
    Object.values(record).forEach(collect);
  }
  collect(document.body);
  let index = 1;
  while (ids.has(`${start}${String(index)}`)) index += 1;
  return `${start}${String(index)}`;
}

export function estimateStaticStepActivations(value: unknown): number {
  if (Array.isArray(value)) {
    return value.reduce(
      (sum: number, item: unknown) => sum + estimateStaticStepActivations(item),
      0,
    );
  }
  const rec = asOptionalRecord(value);
  if (!rec) return 0;
  const kind = readString(rec, "kind");
  if (kind === "action" || kind === "task") {
    return Math.max(1, readNumber(rec, "max_attempts", 1));
  }
  if (kind === "choice") {
    let largest = estimateStaticStepActivations(rec.otherwise);
    const cases: unknown[] = Array.isArray(rec.cases) ? rec.cases : [];
    for (const entry of cases) {
      largest = Math.max(largest, estimateStaticStepActivations(asOptionalRecord(entry)?.then));
    }
    return 1 + largest;
  }
  if (kind === "for_each") {
    const maxItems = Math.max(1, readNumber(rec, "max_items", 1));
    const bodyCost = Math.max(1, estimateStaticStepActivations(rec.body));
    const afterBatchCost = rec.after_batch ? estimateStaticStepActivations(rec.after_batch) : 0;
    const batchSize = Math.max(1, readNumber(rec, "batch_size", 1));
    return 1 + maxItems * bodyCost + Math.ceil(maxItems / batchSize) * afterBatchCost;
  }
  if (kind === "repeat") {
    const maxIter = Math.max(1, readNumber(rec, "max_iterations", 1));
    const bodyCost = Math.max(1, estimateStaticStepActivations(rec.body));
    return 1 + maxIter * bodyCost;
  }
  if (kind === "sequence") return 1 + estimateStaticStepActivations(rec.steps);
  if (kind === "parallel") return 1 + estimateStaticStepActivations(rec.branches);
  return kind ? 1 : 0;
}

// Leave out-of-range definitions to authoritative validation. The editor's optional
// margin must not itself push an admissible draft past the v1.2 schema ceiling.
export function suggestedActivations(bound: number): number {
  return bound > 100_000 ? bound : Math.min(100_000, bound + 8);
}

function ensureBudgetForAddedNode(updated: WorkflowDocument, addedKind: string): WorkflowDocument {
  const budget = asOptionalRecord(updated.budget);
  if (!budget) return updated;
  const staticBound = Math.max(1, estimateStaticStepActivations(updated.body));
  const prevActivations = readNumber(budget, "max_step_activations", 0);
  const nextActivations = Math.max(prevActivations, suggestedActivations(staticBound));
  const prevConcurrent = readNumber(budget, "max_concurrent_action_executions", 0);
  const nextConcurrent = addedKind === "parallel" ? Math.max(prevConcurrent, 4) : prevConcurrent;
  if (nextActivations === prevActivations && nextConcurrent === prevConcurrent) {
    return updated;
  }
  return {
    ...updated,
    budget: {
      ...budget,
      max_step_activations: nextActivations,
      ...(updated.schema_version === "unleash.workflow.v1"
        ? {}
        : { max_concurrent_action_executions: nextConcurrent }),
    },
  };
}

export function appendWorkflowNode(
  document: WorkflowDocument,
  selectedPath: string | null,
  node: WorkflowDocument,
): WorkflowDocument {
  const path = selectedPath && workflowNodeAt(document, selectedPath) ? selectedPath : "/body";
  const keys = parts(path);
  const selected = workflowNodeAt(document, path);
  const addedKind = readString(node, "kind");
  if (selected && isWorkflowDraftPlaceholder(selected)) {
    return ensureBudgetForAddedNode(
      replaceAt(document, keys, {
        ...node,
        id: readString(selected, "id") || node.id,
      }) as WorkflowDocument,
      addedKind,
    );
  }
  const parent = at(document, keys.slice(0, -1));
  if (Array.isArray(parent) && keys.at(-2) === "steps") {
    const siblings: unknown[] = parent;
    const index = Number(keys.at(-1)) + (selected?.kind === "fail" ? 0 : 1);
    return ensureBudgetForAddedNode(
      replaceAt(document, keys.slice(0, -1), [
        ...siblings.slice(0, index),
        node,
        ...siblings.slice(index),
      ]) as WorkflowDocument,
      addedKind,
    );
  }
  if (selected?.kind === "sequence" && Array.isArray(selected.steps)) {
    const steps: unknown[] = selected.steps;
    const firstStop = steps.findIndex((step) => asOptionalRecord(step)?.kind === "fail");
    const index = firstStop === -1 ? steps.length : firstStop;
    return ensureBudgetForAddedNode(
      replaceAt(document, keys, {
        ...selected,
        steps: [...steps.slice(0, index), node, ...steps.slice(index)],
      }) as WorkflowDocument,
      addedKind,
    );
  }
  return ensureBudgetForAddedNode(
    replaceAt(document, keys, {
      id: nextWorkflowNodeId(document, "sequence"),
      kind: "sequence",
      steps: selected ? (selected.kind === "fail" ? [node, selected] : [selected, node]) : [node],
    }) as WorkflowDocument,
    addedKind,
  );
}

export function moveWorkflowNode(
  document: WorkflowDocument,
  path: string,
  direction: -1 | 1,
): WorkflowDocument {
  const keys = parts(path);
  const parent = at(document, keys.slice(0, -1));
  const index = Number(keys.at(-1));
  if (!Array.isArray(parent) || index + direction < 0 || index + direction >= parent.length)
    return document;
  const updated: unknown[] = [...(parent as unknown[])];
  [updated[index], updated[index + direction]] = [updated[index + direction], updated[index]];
  return replaceAt(document, keys.slice(0, -1), updated) as WorkflowDocument;
}

export function canAddWorkflowBranch(count: number): boolean {
  return count < 50;
}

export function removeWorkflowNode(document: WorkflowDocument, path: string): WorkflowDocument {
  const keys = parts(path);
  const parent = at(document, keys.slice(0, -1));
  // Required children and the final child remain editable in place. The daemon validates semantics.
  if (!Array.isArray(parent) || parent.length < 2) return document;
  if (keys.at(-2) === "branches") {
    const group = asOptionalRecord(at(document, keys.slice(0, -2)));
    const threshold = group?.join === "quorum" ? readNumber(group, "required_successes", 1) : 1;
    if (parent.length <= Math.max(2, threshold)) return document;
  }
  return replaceAt(
    document,
    keys.slice(0, -1),
    parent.filter((_, index) => String(index) !== keys.at(-1)),
  ) as WorkflowDocument;
}
