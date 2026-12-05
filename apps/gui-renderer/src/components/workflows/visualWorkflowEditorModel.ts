// SPDX-License-Identifier: Apache-2.0
import { asOptionalRecord, readString } from "../../spaces/shared";

export type WorkflowDocument = Record<string, unknown>;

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

function replaceReference(value: unknown, oldId: string, newId: string): unknown {
  if (Array.isArray(value))
    return value.map((child: unknown) => replaceReference(child, oldId, newId));
  const record = asOptionalRecord(value);
  if (!record) return value;
  return Object.fromEntries(
    Object.entries(record).map(([key, child]) => {
      if (key === "path" && typeof child === "string") {
        for (const root of ["results", "items"]) {
          const prefix = `/${root}/${oldId}`;
          if (child === prefix || child.startsWith(`${prefix}/`)) {
            return [key, `/${root}/${newId}${child.slice(prefix.length)}`];
          }
        }
      }
      return [key, replaceReference(child, oldId, newId)];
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
  return id && typeof patch.id === "string" && patch.id !== id
    ? (replaceReference(updated, id, patch.id) as WorkflowDocument)
    : updated;
}

export function nextWorkflowNodeId(document: WorkflowDocument, prefix = "step"): string {
  const ids = new Set<string>();
  function collect(value: unknown) {
    if (Array.isArray(value)) value.forEach(collect);
    const record = asOptionalRecord(value);
    if (!record) return;
    if (typeof record.id === "string") ids.add(record.id);
    Object.values(record).forEach(collect);
  }
  collect(document.body);
  let index = 1;
  while (ids.has(`${prefix}.${String(index)}`)) index += 1;
  return `${prefix}.${String(index)}`;
}

export function appendWorkflowNode(
  document: WorkflowDocument,
  selectedPath: string | null,
  node: WorkflowDocument,
): WorkflowDocument {
  const path = selectedPath && workflowNodeAt(document, selectedPath) ? selectedPath : "/body";
  const keys = parts(path);
  const parent = at(document, keys.slice(0, -1));
  if (Array.isArray(parent)) {
    const siblings: unknown[] = parent;
    const index = Number(keys.at(-1));
    return replaceAt(document, keys.slice(0, -1), [
      ...siblings.slice(0, index + 1),
      node,
      ...siblings.slice(index + 1),
    ]) as WorkflowDocument;
  }
  const selected = workflowNodeAt(document, path);
  if (selected?.kind === "sequence" && Array.isArray(selected.steps)) {
    const steps: unknown[] = selected.steps;
    return replaceAt(document, keys, {
      ...selected,
      steps: [...steps, node],
    }) as WorkflowDocument;
  }
  return replaceAt(document, keys, {
    id: nextWorkflowNodeId(document, "sequence"),
    kind: "sequence",
    steps: selected ? [selected, node] : [node],
  }) as WorkflowDocument;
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

export function removeWorkflowNode(document: WorkflowDocument, path: string): WorkflowDocument {
  const keys = parts(path);
  const parent = at(document, keys.slice(0, -1));
  // Required children and the final child remain editable in place. The daemon validates semantics.
  if (!Array.isArray(parent) || parent.length < 2) return document;
  if (keys.at(-2) === "branches" && parent.length < 3) return document;
  return replaceAt(
    document,
    keys.slice(0, -1),
    parent.filter((_, index) => String(index) !== keys.at(-1)),
  ) as WorkflowDocument;
}
