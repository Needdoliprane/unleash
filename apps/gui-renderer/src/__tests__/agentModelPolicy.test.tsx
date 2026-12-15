// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { HierarchyPanel } from "../components/HierarchyPanel";
import type { GuiQueryInput, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000101";
const OTHER_PROJECT = "00000000-0000-4000-8000-000000000102";
const ROLE = "00000000-0000-4000-8000-000000000111";
const NEXT_ROLE = "00000000-0000-4000-8000-000000000112";
const HIDDEN_ROLE = "00000000-0000-4000-8000-000000000113";
const STREAM = "00000000-0000-4000-8000-000000000301";
const POLICY = "model-policy.local";
const ALTERNATE_POLICY = "model-policy.revised";

function agent(index: number, role: string | null, project = PROJECT) {
  return {
    agent_id: "00000000-0000-4000-8000-00000000020" + String(index),
    name: "Agent " + String(index),
    level: "n",
    project_id: project,
    revision: 1,
    role_version_id: role,
    state: "active",
    model: "modèle-test",
  };
}

function ok(result: unknown): QueryResponse {
  return { request_id: STREAM, watermark: { stream_id: STREAM, sequence: 0 }, result };
}

function version(versionId: string, id = POLICY, project: string = PROJECT) {
  return {
    version_id: versionId,
    entry_kind: "role",
    scope_kind: "project",
    namespace: project,
    status: "published",
    model_policy: {
      policy_ref: { id, version: 3 },
      required_capabilities: ["structured_output"],
      fallback_allowed: false,
    },
  };
}

function card(name: string) {
  return screen.getByRole("button", { name: new RegExp("Inspecter " + name) });
}

function show(transport: FixtureTransport, projectId = PROJECT, compactOrganization = false) {
  return (
    <HierarchyPanel
      transport={transport}
      projectId={projectId}
      enabled
      attempt={0}
      compactOrganization={compactOrganization}
      onRefresh={() => {}}
    />
  );
}

const background = {
  GetActivitySnapshot: ok({ sequence: 0, recent_events: [] }),
  ListInvocations: ok({ items: [] }),
  DiscoverTerminals: ok({ items: [] }),
};

describe("T-F014 — politique modèle du rôle exact des agents", () => {
  it("partage une lecture entre cartes visibles et inspecteur, sans lire les rôles hors graphe", async () => {
    const user = userEvent.setup();
    const agents = [agent(1, ROLE), agent(2, ROLE), agent(3, null), agent(4, HIDDEN_ROLE)];
    const transport = new FixtureTransport({
      queries: {
        ...background,
        ListAgents: ok({ items: agents }),
        GetAgent: ok(agents[0]),
        GetRoleVersion: ok(version(ROLE)),
      },
    });

    render(show(transport));
    await screen.findByRole("button", { name: /Inspecter Agent 1/ });
    expect(await within(card("Agent 1")).findByText(/model-policy\.local v3/)).toBeVisible();
    expect(card("Agent 1")).toHaveAccessibleDescription(/Politique modèle.*model-policy\.local v3/);
    expect(within(card("Agent 1")).getByText(/modèle-test/)).toBeVisible();
    expect(within(card("Agent 2")).getByText(/model-policy\.local v3/)).toBeVisible();
    expect(within(card("Agent 3")).getByText(/Aucun rôle publié/)).toBeVisible();
    expect(screen.queryByRole("button", { name: /Inspecter Agent 4/ })).toBeNull();
    await user.click(card("Agent 1"));
    const inspector = within(screen.getByTestId("hierarchy-inspector"));
    expect(await inspector.findByText("model-policy.local v3", { exact: true })).toBeVisible();
    expect(inspector.getByText("Politique modèle du rôle")).toBeVisible();
    expect(inspector.getByText("modèle-test")).toBeVisible();

    expect(transport.queries("GetRoleVersion").map(({ request }) => request)).toEqual([
      { project_id: PROJECT, payload: { registry_version_id: ROLE } },
    ]);
  });

  it("attend l’ouverture du graphe et distingue lecture en cours, absence de preuve et erreur", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ...background,
        ListAgents: ok({ items: [agent(1, ROLE), agent(2, NEXT_ROLE), agent(3, null)] }),
        GetRoleVersion: ({ payload }) => {
          if (payload.registry_version_id === NEXT_ROLE) throw new Error("Indisponible");
          return ok({ ...version(ROLE), model_policy: undefined });
        },
      },
    });
    transport.hold("GetRoleVersion");

    render(show(transport, PROJECT, true));
    const summary = await screen.findByText(/3 agents chargés/);
    expect(transport.queries("GetRoleVersion")).toHaveLength(0);
    await user.click(summary);
    expect(await within(card("Agent 1")).findByText(/Lecture de la politique/)).toBeVisible();
    expect(within(card("Agent 3")).getByText(/Aucun rôle publié/)).toBeVisible();
    await waitFor(() => {
      expect(transport.queries("GetRoleVersion")).toHaveLength(2);
    });
    await act(() => transport.release("GetRoleVersion"));
    expect(await within(card("Agent 1")).findByText(/Politique non renseignée/)).toBeVisible();
    expect(await within(card("Agent 2")).findByText(/Politique indisponible/)).toBeVisible();
  });

  it("écarte une version d’un autre projet et la réponse tardive du projet précédent", async () => {
    let resolvePrevious: (response: QueryResponse) => void = () => {};
    const previous = new Promise<QueryResponse>((resolve) => {
      resolvePrevious = resolve;
    });
    const transport = new FixtureTransport({
      queries: {
        ...background,
        ListAgents: ({ project_id }) => ok({ items: [agent(1, ROLE, project_id ?? undefined)] }),
        GetRoleVersion: ({ project_id }) =>
          project_id === PROJECT ? previous : ok(version(ROLE, ALTERNATE_POLICY, PROJECT)),
      },
    });

    const { rerender } = render(show(transport));
    await waitFor(() => {
      expect(transport.queries("GetRoleVersion")).toHaveLength(1);
    });
    rerender(show(transport, OTHER_PROJECT));
    await waitFor(() => {
      expect(transport.queries("GetRoleVersion")).toHaveLength(2);
    });
    await act(async () => {
      resolvePrevious(ok(version(ROLE)));
      await previous;
    });
    expect(await within(card("Agent 1")).findByText(/Politique indisponible/)).toBeVisible();
    expect(screen.queryByText(/model-policy\.(local|revised)/)).toBeNull();
  });

  it("actualise le rôle de l’inspecteur quand GetAgent confirme une version plus récente ou sa disparition", async () => {
    const user = userEvent.setup();
    let detail = agent(1, NEXT_ROLE);
    const transport = new FixtureTransport({
      queries: {
        ...background,
        ListAgents: ok({ items: [agent(1, ROLE)] }),
        GetAgent: () => ok({ ...detail, revision: 2 }),
        GetRoleVersion: ({ payload }: GuiQueryInput) => {
          return payload.registry_version_id === ROLE
            ? ok(version(ROLE))
            : ok(version(NEXT_ROLE, ALTERNATE_POLICY));
        },
      },
    });

    render(show(transport));
    await waitFor(() => {
      expect(within(card("Agent 1")).getByText(/model-policy\.local v3/)).toBeVisible();
    });
    await user.click(card("Agent 1"));
    expect(
      within(screen.getByTestId("hierarchy-inspector")).queryByText(/model-policy\.local/),
    ).toBeNull();
    expect(
      await within(screen.getByTestId("hierarchy-inspector")).findByText("model-policy.revised v3"),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Fermer le détail" }));
    detail = agent(1, null);
    await user.click(card("Agent 1"));
    const inspector = within(screen.getByTestId("hierarchy-inspector"));
    expect(await inspector.findByText("Aucun rôle publié")).toBeVisible();
    expect(inspector.queryByText(/model-policy\.(local|revised)/)).toBeNull();
    expect(inspector.queryByText("Version du rôle publié")).toBeNull();
  });

  it("UX-M58-09 : affiche le nom lisible du rôle publié dans l’inspecteur et masque l’UUID dans Détails techniques", async () => {
    const user = userEvent.setup();
    const agents = [agent(1, ROLE)];
    const transport = new FixtureTransport({
      queries: {
        ...background,
        ListAgents: ok({ items: agents }),
        GetAgent: ok(agents[0]),
        GetRoleVersion: ok({
          ...version(ROLE),
          role_id: "role.asterive.dora-n2",
          version: 1,
        }),
      },
    });

    render(show(transport));
    await user.click(await screen.findByRole("button", { name: /Inspecter Agent 1/ }));
    const inspector = within(screen.getByTestId("hierarchy-inspector"));
    expect(await inspector.findByText("role.asterive.dora-n2 v1")).toBeVisible();
    const details = inspector.getByText("Détails techniques de l’agent").closest("details");
    expect(details).not.toBeNull();
    expect(details?.hasAttribute("open")).toBe(false);
    expect(within(details as HTMLElement).getByText(ROLE)).toBeInTheDocument();
  });
});
