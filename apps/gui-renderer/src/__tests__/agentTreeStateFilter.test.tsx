// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { AgentTreePanel } from "../components/AgentTreePanel";
import { decodeAgentTreeNodes } from "../ipc/connectedProjections";

const page = decodeAgentTreeNodes({
  items: [
    {
      agent_id: "a",
      name: "Atlas",
      level: "n_plus2",
      state: "active",
      invocation_state: "running",
    },
    {
      agent_id: "b",
      name: "Boreal",
      level: "n_plus1",
      state: "blocked",
      invocation_state: "waiting",
    },
    { agent_id: "c", name: "Cèdre", level: "n", state: "eligible", invocation_state: "none" },
    { agent_id: "d", name: "Delta", level: "n", state: "retired", invocation_state: "none" },
    { agent_id: "e", name: "Eole", level: "n", state: "paused", invocation_state: "none" },
  ],
});
function setup() {
  const select = vi.fn();
  render(
    <AgentTreePanel agents={page} pool={null} selectedAgentId={null} onSelectAgent={select} />,
  );
  const filter = screen.getByTestId("agent-filter-input");
  return {
    filter,
    select,
    query: (value: string) => {
      fireEvent.input(filter, { target: { value } });
    },
  };
}
function rows() {
  return screen.queryAllByRole("treeitem").map((el) => el.dataset.agentId);
}
it.each([
  ["Bloqué", "b"],
  ["ÉLIGIBLE", "c"],
  ["Retiré", "d"],
  ["En pause", "e"],
  ["Actif", "a"],
  ["En cours", "a"],
  ["En attente", "b"],
])("retrouve le libellé visible %s", (label, id) => {
  const { query } = setup();
  expect(screen.getByTestId("agent-row-" + id).textContent.toLowerCase()).toContain(
    label.toLowerCase(),
  );
  query(label);
  expect(rows(), "le filtre doit retrouver le libellé affiché").toEqual([id]);
});
it("donne la même ligne avec le code historique, le nom et le libellé, sans sélection parasite", async () => {
  const user = userEvent.setup();
  const { query, select } = setup();
  for (const term of ["blocked", "  boreal ", "bloqué"]) {
    query(term);
    expect(rows(), "le filtre doit retrouver le libellé affiché").toEqual(["b"]);
  }
  expect(select).not.toHaveBeenCalled();
  screen.getByRole("treeitem").focus();
  await user.keyboard("{Enter}");
  expect(select).toHaveBeenCalledExactlyOnceWith(page[1]);
  query("introuvable");
  expect(rows()).toEqual([]);
  await user.click(screen.getByRole("button", { name: "Effacer" }));
  expect(rows()).toEqual(["a", "b", "c", "d", "e"]);
});
it("attend la fin de composition avant de remplacer les résultats", () => {
  const { filter, query } = setup();
  query("Atlas");
  expect(rows()).toEqual(["a"]);
  fireEvent.compositionStart(filter);
  query("Éligible");
  expect(rows()).toEqual(["a"]);
  fireEvent.compositionEnd(filter);
  expect(rows(), "le filtre doit retrouver le libellé affiché").toEqual(["c"]);
});

it("préserve les recherches par nom et code, même quand aucun filtre ne correspond", () => {
  const { query } = setup();
  query("blocked");
  expect(rows()).toEqual(["b"]);
  query("Cèdre");
  expect(rows()).toEqual(["c"]);
  query("introuvable");
  expect(rows()).toEqual([]);
  query("  ");
  expect(rows()).toEqual(["a", "b", "c", "d", "e"]);
});
