// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import {
  decodeReportChoices,
  decodeReportSnapshot,
  reportChoiceLabel,
  reportDate,
  reportReference,
  reportScopeLabel,
  reportStatusLabel,
  reportTitle,
} from "../spaces/reportPresentation";
const id = "00000000-0000-4000-8000-000000000101";
const alternate = "00000000-0000-4000-8000-000000000102";
it("réassocie les dates à leurs rapports, y compris à l’époque Unix et en ordre inverse", () => {
  const initial = [
    { report_id: id, title: "project " + id, scope: "project", created_at_ms: 0 },
    { report_id: alternate, title: "Journal des choix", scope: "mission" },
  ];
  for (const items of [initial, [...initial].reverse()]) {
    const all = decodeReportChoices({ items });
    expect(all.map((r) => r.reportId)).toEqual(items.map((i) => i.report_id));
    const epoch = all.find((r) => r.reportId === id);
    const undated = all.find((r) => r.reportId === alternate);
    if (!epoch || !undated) throw new Error("Catalogue incomplet");
    const formatted = new Intl.DateTimeFormat("fr-FR", {
      dateStyle: "medium",
      timeStyle: "medium",
    }).format(new Date(0));
    expect(reportChoiceLabel(epoch, "Atlas"), "époque Unix conservée").toBe(
      "#000000000101 · Rapport du projet Atlas · " + formatted,
    );
    expect(reportChoiceLabel(undated, null)).toBe("#000000000102 · Journal des choix");
    expect(undated.capturedAt).toBeNull();
  }
});

it("conserve un titre métier et fournit des libellés de repli quand seul le sujet est connu", () => {
  expect(reportTitle("project décembre", "project", id, "Atlas")).toBe("project décembre");
  expect(reportTitle(id, "project", id, null)).toBe("Rapport du projet");
  expect(reportTitle(id, "mission", id, null)).toBe("Rapport de mission");
  expect(reportTitle(id, "inconnue", id, "Atlas")).toBe("Rapport");
  expect(reportScopeLabel("project")).toBe("Projet");
  expect(reportScopeLabel("inconnue")).toBe("Rapport");
  expect(reportReference(alternate)).toBe("#000000000102");
  expect(reportDate(null)).toBeUndefined();
  expect(reportDate(Number.NaN)).toBeUndefined();
});

it("distingue complétude, incertitude et absence de statut", () => {
  expect(["complete", "partial", "outcome_unknown", ""].map(reportStatusLabel)).toEqual([
    "Complet",
    "Partiel",
    "Résultat incertain",
    "État non renseigné",
  ]);
});

it("préserve les liens d’une ligne, les clés métier et les sources indisponibles", () => {
  const snapshot = decodeReportSnapshot({
    report_id: id,
    scope: "run",
    created_at_ms: 0,
    subject_id: alternate,
    as_of_sequence: 0,
    rows: [
      { key: alternate, verdict: "observed_success", evidence_ref: "observation-7" },
      { key: "Facture numéro 8", verdict: "outcome_unknown" },
      null,
      {},
    ],
    missing_sources: ["mesure-8", null, "reçu-9"],
    sections: { requested: ["outcome", null, "costs"] },
  });
  expect(snapshot).toMatchObject({
    id,
    capturedAt: 0,
    subject: alternate,
    sequence: 0,
    missing: ["mesure-8", "reçu-9"],
    sections: [],
    unavailableSections: ["outcome", "costs"],
  });
  expect(snapshot.rows).toEqual([
    {
      label: "Action 1",
      actionRef: alternate,
      verdict: "observed_success",
      evidenceRef: "observation-7",
    },
    { label: "Facture numéro 8", actionRef: null, verdict: "outcome_unknown", evidenceRef: null },
    { label: "Ligne", actionRef: null, verdict: "unknown", evidenceRef: null },
  ]);
});
it("n’attribue ni ligne ni horodatage ni séquence à un relevé sans valeurs", () => {
  expect(decodeReportSnapshot({ report_id: id })).toMatchObject({
    id,
    rows: [],
    sections: [],
    missing: [],
    capturedAt: null,
    sequence: null,
    unavailableSections: [],
  });
  expect(() => decodeReportSnapshot(null)).toThrow("Projection IPC illisible");
});
