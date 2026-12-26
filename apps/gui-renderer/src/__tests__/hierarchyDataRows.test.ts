// SPDX-License-Identifier: Apache-2.0
import { expect, it } from "vitest";
import {
  decodeHierarchyAgentPage,
  decodeInvocations,
  decodeMissionRows,
  missionTitle,
  withVisibleAncestors,
} from "../components/hierarchyData";

const agents = [
  { agent_id: "strat", level: "n_plus2", state: "dormant", project_id: null, name: "Sommet" },
  {
    agent_id: "pilote",
    level: "n_plus1",
    organization_parent_id: "strat",
    state: "eligible",
    project_id: "p",
    revision: 0,
    role_version_id: "r",
  },
  {
    agent_id: "acteur",
    level: "n",
    organization_parent_id: "pilote",
    state: "active",
    project_id: "p",
    name: "   ",
  },
  {
    agent_id: "autre",
    level: "n",
    organization_parent_id: "pilote",
    state: "blocked",
    project_id: "p",
    name: "Relecture",
  },
  { agent_id: "secteur", level: "n", state: "paused", project_id: "q" },
  { id: "ancien", level: "n", state: "retired", project_id: "q" },
];
it("préserve les trois niveaux et les formes d’état sérialisées par Rust", () => {
  const page = decodeHierarchyAgentPage({ items: agents, next_cursor: "suite" });
  expect(page.nextCursor).toBe("suite");
  expect(page.items.map((row) => row.node.level)).toEqual(["N+2", "N+1", "N", "N", "N", "N"]);
  expect(page.items.map((row) => row.node.logicalState)).toEqual([
    "dormant",
    "eligible",
    "active",
    "blocked",
    "paused",
    "retired",
  ]);
  expect(page.items.map((row) => row.node.depth)).toEqual([0, 1, 2, 2, 0, 0]);
  expect(page.items.map((row) => row.name)).toEqual([
    "Sommet",
    "Responsable 1",
    "Exécutant 1",
    "Relecture",
    "Exécutant 3",
    "Exécutant 4",
  ]);
  expect(page.items[1]).toMatchObject({ revision: 0, projectId: "p", roleVersionId: "r" });
  expect(page.items[0]?.projectId).toBeNull();
});
it("rattache les ascendants sans doublon et préserve l’ordre des lignes principales", () => {
  const rows = decodeHierarchyAgentPage(agents).items;
  const primary = rows.slice(2, 4);
  const ids = (items: typeof rows) => items.map((row) => row.node.id);
  expect(ids(withVisibleAncestors(primary, rows)), "rattacher les deux niveaux ascendants").toEqual(
    ["acteur", "autre", "pilote", "strat"],
  );
  expect(ids(withVisibleAncestors(primary, rows.slice(1)))).toEqual(["acteur", "autre", "pilote"]);
  expect(ids(withVisibleAncestors(primary, []))).toEqual(["acteur", "autre"]);
  expect(ids(withVisibleAncestors([], rows))).toEqual([]);
  expect(ids(primary)).toEqual(["acteur", "autre"]);
});
it("privilégie la ligne choisie et ne fabrique pas un parent manquant", () => {
  const one = decodeHierarchyAgentPage([
    { agent_id: "pilote", name: "Dernière lecture", organization_parent_id: "strat" },
  ]);
  const rows = withVisibleAncestors(one.items, decodeHierarchyAgentPage({ agents }).items);
  expect(rows.map((r) => r.name)).toEqual(["Dernière lecture", "Sommet"]);
  expect(one.nextCursor).toBeNull();
  expect(decodeHierarchyAgentPage({ items: [{}] }).items).toEqual([]);
  expect(() => decodeHierarchyAgentPage({ items: [null] })).toThrow(/objet attendu/);
});
it("distingue l’ordre d’une tentative et l’absence de donnée", () => {
  const rows = decodeInvocations({
    invocations: [
      {
        invocation_id: "v1",
        agent_id: "acteur",
        attempt: 0,
        revision: 0,
        run_id: "r1",
        state: "waiting",
        wait_reason: "outcome",
      },
      { invocation_id: "v2", agent_id: "acteur", state: "running" },
      { invocation_id: "incomplet" },
      { agent_id: "autre" },
    ],
  });
  expect(rows).toHaveLength(2);
  expect(rows[0]).toMatchObject({
    id: "v1",
    attempt: 0,
    revision: 0,
    runId: "r1",
    waitReason: "outcome",
  });
  expect(rows[1]).toMatchObject({
    id: "v2",
    attempt: null,
    revision: null,
    runId: null,
    waitReason: null,
  });
});
it("nomme la mission à partir du projet et de sa position si le titre manque", () => {
  const rows = decodeMissionRows({
    items: [
      {
        mission_id: "m",
        owner_kind: "agent",
        owner_ref: "pilote",
        revision: 0,
        title: "  Pièces  ",
      },
      { mission_id: "n", revision: 1, title: "n" },
      { mission_id: "o", revision: 2, title: "00000000-0000-4000-8000-000000000022" },
      { mission_id: "p", revision: 3, title: " " },
      { mission_id: "sans-revision" },
      { revision: 4 },
    ],
  });
  expect(rows.map((m, i) => missionTitle(m, i, i % 2 === 0 ? "Atlas" : undefined))).toEqual([
    "Pièces",
    "Mission 2",
    "Mission 3 · Atlas",
    "Mission 4",
  ]);
  expect(rows.map((m) => m.ownerAgentId)).toEqual(["pilote", null, null, null]);
});
