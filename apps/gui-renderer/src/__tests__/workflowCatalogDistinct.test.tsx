// SPDX-License-Identifier: Apache-2.0
// T-F014-007. La liste présente des versions et le champ identifiant propose des noms.
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";
const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
async function open(names: string[]) {
  const items = names
    .map((name, i) => ({
      workflow_id: name,
      workflow_version_id: id(i + 1),
      version: i + 1,
      status: "published",
      digest: "sha256:" + "a".repeat(64),
    }))
    .reverse();
  const reply = (result: unknown) => ({ result, request_id: id(110), watermark: null });
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: ({ payload }) => reply({ items: payload.visibility === "draft" ? [] : items }),
      ListRuns: reply({ items: [] }),
    },
  });
  render(
    <WorkflowDraftsSection transport={transport} projectId={id(101)} onNavigateRuns={() => {}} />,
  );
  await act(async () => {
    await Promise.resolve();
  });
  return transport;
}
it.each([
  [["wf.recueil", "wf.recueil"], ["wf.recueil"]],
  [
    ["wf.atlas", "wf.recueil", "wf.atlas", "wf.boreal", "wf.recueil"],
    ["wf.recueil", "wf.boreal", "wf.atlas"],
  ],
  [
    ["wf.recueil", "wf.recueil.bis"],
    ["wf.recueil.bis", "wf.recueil"],
  ],
])(
  "conserve chaque version de %j avec un choix par identifiant logique",
  async (names, expected) => {
    const pending = open(names);
    await expect(pending, "catalogue de versions affichable").resolves.toBeDefined();
    const transport = await pending;
    expect(screen.getAllByRole("button", { name: "Voir le graphe" })).toHaveLength(names.length);
    for (const [index, name] of names.entries()) {
      expect(
        screen.getAllByTitle(name).some((e) => e.textContent.endsWith("v" + String(index + 1))),
      ).toBe(true);
    }
    fireEvent.click(screen.getByText("Édition avancée et contrôle des exécutions"));
    const user = userEvent.setup();
    const filter = screen.getByRole("combobox", { name: "Identifiant workflow à publier" });
    await user.clear(filter);
    await user.type(filter, "wf.");
    const options = await screen.findAllByRole("option");
    expect(options.map((o) => o.textContent)).toEqual(expected);
    await user.click(options[0] ?? filter);
    expect(filter).toHaveValue(expected[0]);
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(0);
  },
);
