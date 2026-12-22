// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { AgentTreePanel } from "../components/AgentTreePanel";
import { TimelinePanel } from "../components/TimelinePanel";
import { buildAgentTree } from "../data/m0Fixtures";
import type { TimelineEventItem } from "../ipc/types";

it("déplace le focus avec la sélection dans l’arbre et conserve les noms complets", async () => {
  const user = userEvent.setup();
  const selected = vi.fn();
  const agents = buildAgentTree(3).map((agent, index) => ({
    ...agent,
    name: `Responsable du périmètre de validation ${String(index + 1)}`,
  }));
  render(
    <AgentTreePanel agents={agents} pool={null} selectedAgentId={null} onSelectAgent={selected} />,
  );
  const rows = screen.getAllByRole("treeitem");
  rows[0]?.focus();
  await user.keyboard("{ArrowDown}");
  expect(rows[1]).toHaveFocus();
  expect(selected).toHaveBeenLastCalledWith(agents[1]);
  await user.keyboard("{End}");
  expect(rows[2]).toHaveFocus();
  await user.keyboard("{Home}");
  expect(rows[0]).toHaveFocus();
  expect(screen.getByText("Responsable du périmètre de validation 1")).toBeVisible();
});

it("garde un DOM borné pour mille agents avec des lignes mesurées", () => {
  render(
    <AgentTreePanel
      agents={buildAgentTree(1000)}
      pool={null}
      selectedAgentId={null}
      onSelectAgent={() => {}}
    />,
  );
  expect(screen.getAllByRole("treeitem").length).toBeGreaterThan(0);
  expect(screen.getAllByRole("treeitem").length).toBeLessThan(80);
});

it("ouvre au clavier un événement du journal compact virtualisé", async () => {
  const user = userEvent.setup();
  const select = vi.fn<(item: TimelineEventItem) => void>();
  render(
    <TimelinePanel
      compact
      demoMode
      totalEvents={100000}
      selectedEventId={null}
      onSelectEvent={select}
    />,
  );
  const row = screen.getAllByTestId(/^event-row-/)[0];
  row?.focus();
  await user.keyboard("{Enter}");
  expect(select).toHaveBeenCalledOnce();
  expect(select.mock.calls[0]?.[0].envelope.sequence, "R3-11: open the focused event").toBe(1);
  expect(select.mock.calls[0]?.[0].envelope.event_id).toBe("00000000-0000-4000-8000-000000000001");
  expect(screen.getAllByRole("listitem").length).toBeLessThan(80);
});
