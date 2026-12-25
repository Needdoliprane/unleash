// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import {
  reportSnapshotToMarkdownAst,
  reportSummaryToMarkdownAst,
} from "../ipc/connectedProjections";

const base = { title: "Essai", scope: "Projet", status: "Complet" };
const summary = {
  ...base,
  reportId: "saisie",
  verdict: null,
  costSummary: null,
  format: "json",
  revision: 1,
};
const rows = [
  { key: "A", verdict: "Terminé" },
  { key: "B", verdict: "Échec" },
];
it("compte les feuilles du titre et du paragraphe du résumé", () => {
  const doc = reportSummaryToMarkdownAst(summary);
  expect(doc.blocks).toHaveLength(2);
  expect(doc.total_nodes, "le compte comprend les nœuds enfants du rapport").toBe(4);
  expect(
    reportSummaryToMarkdownAst({ ...summary, verdict: "Reçu", costSummary: "0 µUSD" }).total_nodes,
  ).toBe(7);
});
it.each([
  { name: "initial", items: [], missing: [], total: 6 },
  { name: "deux actions", items: rows, missing: [], total: 11 },
  { name: "deux actions et une source manquante", items: rows, missing: ["fichier"], total: 14 },
])("respecte la structure Rust du rapport $name", ({ items, missing, total }) => {
  const result = reportSnapshotToMarkdownAst({ ...base, rows: items, missing_sources: missing });
  expect(result.total_nodes, "le compte comprend les nœuds enfants du rapport").toBe(total);
  expect(result.blocks.map((b) => b.kind)).toEqual([
    "heading",
    "paragraph",
    ...(items.length ? ["list"] : []),
    ...(missing.length ? ["blockquote"] : []),
  ]);
  expect(result.truncated).toBe(false);
});
it("compte les seules lignes produites et conserve la valeur et l’ordre du texte", () => {
  const value = reportSnapshotToMarkdownAst({
    ...base,
    rows: [null, rows[1], true],
    missing_sources: [null],
  });
  expect(value.blocks[2]).toEqual({
    kind: "list",
    ordered: false,
    start: 1,
    items: [[{ kind: "paragraph", children: [{ kind: "text", text: "B : Échec" }] }]],
  });
  expect(value.total_nodes, "le compte comprend les nœuds enfants du rapport").toBe(9);
});
it("n’introduit aucun bloc pour une référence ou une donnée vide", () => {
  const empty = reportSnapshotToMarkdownAst({ ...base, rows: [null], missing_sources: [] });
  expect(empty.blocks).toHaveLength(2);
  expect(empty.blocks).toEqual(reportSnapshotToMarkdownAst(base).blocks);
});
