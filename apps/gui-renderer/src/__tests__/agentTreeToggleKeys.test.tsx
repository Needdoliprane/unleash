// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { AgentTreePanel } from "../components/AgentTreePanel";
import { decodeAgentTreeNodes } from "../ipc/connectedProjections";
const nodes = decodeAgentTreeNodes({
  items: [
    { agent_id: "a", name: "Alpha", level: "n_plus2", state: "active" },
    {
      agent_id: "b",
      name: "Bravo",
      level: "n_plus1",
      organization_parent_id: "a",
      state: "active",
    },
    { agent_id: "c", name: "Charlie", level: "n", organization_parent_id: "b", state: "eligible" },
    { agent_id: "d", name: "Delta", level: "n", organization_parent_id: "a", state: "eligible" },
  ],
});
function setup() {
  const select = vi.fn();
  render(<AgentTreePanel agents={nodes} pool={null} selectedAgentId="d" onSelectAgent={select} />);
  return select;
}
function ids() {
  return screen.getAllByRole("treeitem").map((el) => el.dataset.agentId);
}
it.each(["{Enter}", " "])(
  "le bouton au clavier %s replie uniquement sa branche, sans sélectionner la ligne",
  async (key) => {
    const user = userEvent.setup();
    const select = setup();
    const button = screen.getByRole("button", { name: "Replier Bravo" });
    button.focus();
    await user.keyboard(key);
    expect(ids(), "le bouton de branche reçoit son activation clavier").toEqual(["a", "b", "d"]);
    expect(screen.getByTestId("agent-row-d")).toHaveAttribute("aria-selected", "true");
    expect(screen.getByTestId("agent-row-b")).toHaveAttribute("aria-expanded", "false");
    expect(screen.getByRole("button", { name: "Déplier Bravo" })).toHaveFocus();
    expect(select).not.toHaveBeenCalled();
    await user.keyboard(key);
    expect(ids()).toEqual(["a", "b", "c", "d"]);
    expect(button).toHaveFocus();
    expect(select).not.toHaveBeenCalled();
  },
);
it("le bouton de la racine au clic et les flèches de ligne conservent le repli imbriqué", async () => {
  const user = userEvent.setup();
  const select = setup();
  await user.click(screen.getByRole("button", { name: "Replier Bravo" }));
  await user.click(screen.getByRole("button", { name: "Replier Alpha" }));
  expect(ids()).toEqual(["a"]);
  const row = screen.getByTestId("agent-row-a");
  row.focus();
  await user.keyboard("{ArrowRight}");
  expect(ids()).toEqual(["a", "b", "d"]);
  await user.keyboard("{ArrowLeft}");
  expect(ids()).toEqual(["a"]);
  expect(select).not.toHaveBeenCalled();
  await user.keyboard("{Enter} ");
  expect(select).toHaveBeenCalledTimes(2);
  expect(select).toHaveBeenLastCalledWith(nodes[0]);
});
