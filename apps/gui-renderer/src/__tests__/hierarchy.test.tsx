// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { HierarchyPanel } from "../components/HierarchyPanel";
import { eventLabel } from "../components/hierarchyData";
import type { CommandReceipt, EventEnvelope, QueryResponse } from "../ipc/types";
import { AgentsSpace } from "../spaces/AgentsSpace";
import { MissionsSpace } from "../spaces/MissionsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000101";
const OTHER_PROJECT = "00000000-0000-4000-8000-000000000102";
const MISSION = "00000000-0000-4000-8000-000000000103";
const STRATEGIST = "00000000-0000-4000-8000-000000000201";
const MANAGER = "00000000-0000-4000-8000-000000000202";
const WORKER = "00000000-0000-4000-8000-000000000203";
const INVOCATION = "00000000-0000-4000-8000-000000000211";
const STREAM = "00000000-0000-4000-8000-000000000301";
const CURSOR = { stream_id: STREAM, sequence: 2 };
const DESTINATION = "00000000-0000-4000-8000-000000000104";
const OTHER_STREAM = "00000000-0000-4000-8000-000000000303";

function okQuery(result: unknown): QueryResponse {
  return { request_id: STREAM, watermark: CURSOR, result };
}

function okReceipt(
  commandId: string,
  aggregateId: string,
  state: CommandReceipt["state"],
  revision: number,
): CommandReceipt {
  return {
    receipt_id: STREAM,
    command_id: commandId,
    aggregate_id: aggregateId,
    state,
    new_revision: revision,
    accepted_at: "2026-12-04T20:01:00Z",
    operation_id: null,
    event_cursor: CURSOR,
  };
}

const AGENTS = [
  {
    agent_id: STRATEGIST,
    level: "n_plus2",
    project_id: PROJECT,
    revision: 1,
    state: "active",
    role_version_id: DESTINATION,
  },
  {
    agent_id: MANAGER,
    level: "n_plus1",
    project_id: PROJECT,
    revision: 2,
    state: "active",
    organization_parent_id: STRATEGIST,
  },
  {
    agent_id: WORKER,
    level: "n",
    project_id: PROJECT,
    revision: 4,
    state: "dormant",
    organization_parent_id: MANAGER,
  },
];

const ASSIGNMENT: EventEnvelope = {
  event_id: "00000000-0000-4000-8000-000000000302",
  stream_id: STREAM,
  sequence: 2,
  event_type: "TaskAssigned",
  schema_version: 1,
  occurred_at: "2026-12-04T20:00:00Z",
  recorded_at: "2026-12-04T20:00:00Z",
  project_id: PROJECT,
  aggregate_id: MISSION,
  aggregate_revision: 1,
  actor_ref: "user:local",
  correlation_id: MISSION,
  causation: { kind: "command", id: MISSION },
  command_id: MISSION,
  payload_hash: "sha256:0000000000000000000000000000000000000000000000000000000000000000",
  payload: { agent_id: WORKER, mission_id: MISSION },
  sensitivity: "project",
};

describe("T-F014 — organisation et échanges alimentés par les projections du daemon", () => {
  it("accorde le nombre d’agents visibles avec la recherche", async () => {
    const user = userEvent.setup();
    const items = Array.from({ length: 4 }, (_, index) => ({
      agent_id: `00000000-0000-4000-8000-00000000040${String(index + 1)}`,
      level: "n_plus2",
      project_id: PROJECT,
      revision: 1,
      state: "dormant",
    }));
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [] }),
        ListInvocations: okQuery({ items: [] }),
        GetAgent: ({ payload }) =>
          okQuery({ agent_id: payload.agent_id, project_id: PROJECT, revision: 1 }),
        DiscoverTerminals: okQuery({ items: [] }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    expect(await screen.findByText("3 agents affichés sur 4")).toBeVisible();
    const search = screen.getByRole("combobox", { name: "Rechercher un agent" });
    await user.type(search, "Stratège 1");
    await user.click(await screen.findByRole("option", { name: /^Stratège 1/u }));
    expect(await screen.findByText("1 agent affiché sur 4")).toBeVisible();
  });

  it("V2-43 — accorde le compteur d’exécutions et le masque avant la lecture", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: AGENTS }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [] }),
        ListInvocations: okQuery({
          items: [
            { invocation_id: INVOCATION, agent_id: MANAGER, revision: 1, state: "running" },
            {
              invocation_id: "00000000-0000-4000-8000-000000000212",
              agent_id: WORKER,
              revision: 1,
              state: "running",
            },
            {
              invocation_id: "00000000-0000-4000-8000-000000000213",
              agent_id: WORKER,
              revision: 2,
              state: "succeeded",
            },
          ],
        }),
      },
    });
    transport.hold("ListInvocations");
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    const graph = within(
      await screen.findByRole("group", { name: "Graphe des niveaux N+2, N+1 et N" }),
    );
    expect(graph.queryByText(/exécutions? chargées?/)).not.toBeInTheDocument();

    await act(() => transport.release("ListInvocations"));
    const manager = graph.getByRole("button", { name: "Inspecter Responsable 1 — N+1" });
    expect(within(manager).getByText("1 exécution chargée")).toBeVisible();
    const strategist = graph.getByRole("button", { name: "Inspecter Stratège 1 — N+2" });
    expect(within(strategist).getByText("Aucune exécution chargée")).toBeVisible();
    const worker = graph.getByRole("button", { name: "Inspecter Exécutant 1 — N" });
    expect(within(worker).getByText("2 exécutions chargées")).toBeVisible();
  });

  it("V2-38 — replie l’organisation remplie de l’accueil sans cacher l’activité et révèle l’agent lié", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: AGENTS }),
        ListInvocations: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [ASSIGNMENT] }),
        GetAgent: ({ payload }) =>
          okQuery({ agent_id: payload.agent_id, project_id: PROJECT, revision: 4 }),
        DiscoverTerminals: okQuery({ items: [] }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
        compactOrganization
      />,
    );
    const summary = await screen.findByText("3 agents chargés · N+2 : 1 · N+1 : 1 · N : 1");
    expect(summary).toHaveAccessibleName("3 agents chargés · N+2 : 1 · N+1 : 1 · N : 1");
    const disclosure = summary.closest("details");
    expect(disclosure).not.toHaveAttribute("open");
    expect(screen.getByRole("region", { name: "Activité récente" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Inspecter Exécutant 1 — N" })).not.toBeVisible();
    await user.click(summary);
    expect(disclosure).toHaveAttribute("open");
    expect(screen.getByRole("button", { name: "Inspecter Exécutant 1 — N" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Inspecter Exécutant 1 — N" }));
    await user.click(summary);
    expect(disclosure).not.toHaveAttribute("open");
    await user.click(screen.getByRole("button", { name: "Fermer le détail" }));
    expect(summary).toHaveFocus();
    await user.click(
      within(screen.getByRole("region", { name: "Activité récente" })).getByRole("button", {
        name: /Tâche affectée/,
      }),
    );
    expect(disclosure).toHaveAttribute("open");
    expect(screen.getByRole("button", { name: "Inspecter Exécutant 1 — N" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Fermer le détail" }));
    expect(
      within(screen.getByRole("region", { name: "Activité récente" })).getByRole("button", {
        name: /Tâche affectée/,
      }),
    ).toHaveFocus();
  });
  it("V2-38 — nomme un seul agent au singulier dans le résumé accessible", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: AGENTS.slice(0, 1) }),
        ListInvocations: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [] }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
        compactOrganization
      />,
    );
    const summary = await screen.findByText("1 agent chargé · N+2 : 1 · N+1 : 0 · N : 0");
    expect(summary).toHaveAccessibleName("1 agent chargé · N+2 : 1 · N+1 : 0 · N : 0");
  });
  it("V2-38 — garde le chargement puis le CTA vide directement accessibles sur l’accueil", async () => {
    const user = userEvent.setup();
    let resolveAgents: (value: QueryResponse) => void = () => {};
    const agents = new Promise<QueryResponse>((resolve) => {
      resolveAgents = resolve;
    });
    const levels: string[] = [];
    const transport = new FixtureTransport({
      queries: {
        ListAgents: () => agents,
        ListInvocations: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [] }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
        compactOrganization
        compactEmpty
        onCreateAgent={(level) => {
          levels.push(level ?? "");
        }}
      />,
    );
    expect(await screen.findByText("Chargement des agents…")).toBeVisible();
    expect(screen.queryByTestId("overview-organization")).toBeNull();
    await act(async () => {
      resolveAgents(okQuery({ items: [] }));
      await agents;
    });
    expect(await screen.findByText("Aucun agent enregistré dans ce projet.")).toBeVisible();
    const create = screen.getByRole("button", { name: "Ajouter un agent" });
    expect(create).toBeVisible();
    await user.click(create);
    expect(levels).toEqual(["N+2"]);
    expect(screen.queryByTestId("overview-organization")).toBeNull();
    expect(screen.getByRole("region", { name: "Activité récente" })).toBeVisible();
  });
  it("permet de distinguer un type encore inconnu sans masquer son fait technique", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: [] }),
        ListInvocations: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({
          sequence: 2,
          recent_events: [{ ...ASSIGNMENT, event_type: "FutureInternalEvent" }],
        }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    const type = await screen.findByText("FutureInternalEvent");
    expect(type).not.toBeVisible();
    await user.click(screen.getByText("Type de l’événement"));
    expect(type).toBeVisible();
  });
  it("nomme en français les faits d’action et conserve un titre français pour les types inconnus", () => {
    const item = (eventType: string) => ({
      envelope: { ...ASSIGNMENT, event_type: eventType },
      severity: "info" as const,
      summary: "",
    });
    expect(eventLabel(item("ActionDispatchCommitted"))).toBe("Envoi de l’action enregistré");
    expect(eventLabel(item("ProviderProbeAdmitted"))).toBe("Test du fournisseur admis");
    expect(eventLabel(item("FutureInternalEvent"))).toBe("Événement du projet");
  });
  it("inspecte l’agent créé en priorité et surligne aussi son parent impliqué dans l’événement", async () => {
    const user = userEvent.setup();
    const created = {
      ...ASSIGNMENT,
      event_type: "AgentCreated",
      aggregate_id: WORKER,
      payload: { agent_id: WORKER, organization_parent_id: MANAGER },
    };
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: AGENTS }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [created] }),
        GetAgent: ({ payload }) =>
          okQuery({ agent_id: payload.agent_id, project_id: PROJECT, revision: 4 }),
        ListInvocations: okQuery({ items: [] }),
        DiscoverTerminals: okQuery({ items: [] }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    await screen.findByRole("button", { name: "Inspecter Exécutant 1 — N" });
    expect(screen.getByRole("button", { name: /Agent créé.*Exécutant 1/ })).toBeVisible();
    await user.click(screen.getByRole("button", { name: /Agent créé/ }));
    expect(screen.getByText("Agent lié · Exécutant 1")).toBeVisible();
    expect(screen.getByRole("button", { name: "Inspecter Exécutant 1 — N" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.getByRole("button", { name: "Inspecter Responsable 1 — N+1" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });
  it("inspecte les trois niveaux, leur lien attesté et un événement sans exposer l’une des révisions par défaut", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListAgents: ({ project_id }) => okQuery({ items: project_id === PROJECT ? AGENTS : [] }),
        GetAgent: ({ payload }) =>
          okQuery({
            agent_id: payload.agent_id,
            project_id: PROJECT,
            session_id: null,
            revision: 8,
            role_version_id:
              AGENTS.find(({ agent_id }) => agent_id === payload.agent_id)?.role_version_id ?? null,
          }),
        GetActivitySnapshot: okQuery({ sequence: 2, recent_events: [ASSIGNMENT] }),
        ListInvocations: okQuery({ items: [] }),
        DiscoverTerminals: okQuery({ items: [] }),
        ListMissions: okQuery({
          items: [
            { mission_id: DESTINATION, project_id: PROJECT, title: "Livraison Atlas", revision: 3 },
          ],
        }),
      },
      commands: {
        RequestAgentReassignment: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, "accepted", 9),
      },
    });
    const pane = render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    const strategy = await screen.findByRole("button", { name: "Inspecter Stratège 1 — N+2" });
    const manager = screen.getByRole("button", { name: "Inspecter Responsable 1 — N+1" });
    const worker = screen.getByRole("button", { name: "Inspecter Exécutant 1 — N" });

    strategy.focus();
    await user.keyboard("{Enter}");
    const inspector = screen.getByRole("complementary", { name: "Détail de la sélection" });
    expect(within(inspector).getByRole("heading", { name: "Stratège 1" })).toBeVisible();
    const agentTechDetails = within(inspector)
      .getByText("Détails techniques de l’agent")
      .closest("details");
    expect(agentTechDetails).not.toBeNull();
    expect(
      within(agentTechDetails as HTMLElement).getByText(DESTINATION, { exact: true }),
    ).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(strategy).toHaveFocus();
    expect(screen.queryByRole("complementary", { name: "Détail de la sélection" })).toBeNull();

    await user.click(manager);
    expect(screen.getByRole("heading", { name: "Responsable 1" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Lien de Responsable 1 à Exécutant 1" }));
    expect(screen.getByText("Rattachement organisationnel enregistré")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Lien de Stratège 1 à Exécutant 1" })).toBeNull();

    const timeline = screen.getByRole("region", { name: "Activité récente" });
    await user.click(within(timeline).getByRole("button", { name: /Tâche affectée/i }));
    expect(screen.getByRole("heading", { name: "Tâche affectée" })).toBeVisible();
    expect(screen.getByText("Agent lié · Exécutant 1")).toBeVisible();
    expect(worker).toHaveAttribute("aria-pressed", "true");
    expect(manager).toHaveAttribute("aria-pressed", "false");
    await user.click(worker);
    expect(within(timeline).getByRole("button", { name: /Tâche affectée/i })).toHaveAttribute(
      "data-related",
      "true",
    );
    await user.click(screen.getByText("Préparer une réaffectation"));
    const reassign = await screen.findByRole("button", { name: "Réaffecter au point sûr" });
    expect(reassign).toBeDisabled();
    await user.click(screen.getByRole("button", { name: /Afficher les choix/ }));
    await user.click(await screen.findByRole("option", { name: /Livraison Atlas/ }));
    await user.click(reassign);
    expect(transport.commands("RequestAgentReassignment")[0]?.request).toMatchObject({
      project_id: PROJECT,
      aggregate_id: WORKER,
      expected_revision: 8,
      payload: { destination_mission_id: DESTINATION, drain_policy: "safe_point" },
    });

    pane.rerender(
      <HierarchyPanel
        transport={transport}
        projectId={OTHER_PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    expect(await screen.findByText("Aucun agent enregistré dans ce projet.")).toBeVisible();
    expect(screen.queryByRole("button", { name: /Inspecter Exécutant/i })).toBeNull();
    expect(screen.queryByRole("button", { name: "Réaffecter au point sûr" })).toBeNull();
    expect(screen.queryByRole("button", { name: /Tâche affectée/i })).toBeNull();
  });

  it("propose les trois niveaux depuis un état vide et laisse le parent porter l’unique actualisation", async () => {
    const user = userEvent.setup();
    const levels: string[] = [];
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({ sequence: 0, recent_events: [] }),
      },
    });
    render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
        showRefresh={false}
        onCreateAgent={(level) => {
          levels.push(level ?? "N");
        }}
      />,
    );
    const add = await screen.findByRole("button", { name: "Ajouter un agent · N+2" });
    await user.click(add);
    await user.click(screen.getByRole("button", { name: "Ajouter un agent · N+1" }));
    await user.click(screen.getByRole("button", { name: "Ajouter un agent · N" }));
    expect(levels).toEqual(["N+2", "N+1", "N"]);
    expect(screen.queryByRole("button", { name: "Actualiser" })).toBeNull();
  });

  it("écoute les faits du projet et ferme le flux lors du changement de portée", async () => {
    let activeStream = STREAM;
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: [] }),
        GetActivitySnapshot: () => okQuery({ stream_id: activeStream, recent_events: [] }),
      },
      stream: { cursor: CURSOR },
    });
    const pane = render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    await screen.findByText("Aucun événement récent.");
    expect(transport.queries("GetActivitySnapshot")).toHaveLength(2);
    act(() => {
      transport.pushNotification({
        kind: "events",
        events: [ASSIGNMENT, ASSIGNMENT],
        cursor: CURSOR,
      });
    });
    expect(await screen.findAllByRole("button", { name: /Tâche affectée/i })).toHaveLength(1);
    activeStream = OTHER_STREAM;
    act(() => {
      transport.pushNotification({
        kind: "snapshot_loaded",
        watermark: { stream_id: OTHER_STREAM, sequence: 1 },
        snapshot: null,
        resync_reason: "cursor_expired",
      });
    });
    expect(await screen.findByText("Aucun événement récent.")).toBeVisible();
    expect(screen.queryByRole("button", { name: /Tâche affectée/i })).toBeNull();
    expect(transport.queries("GetActivitySnapshot")).toHaveLength(3);
    pane.rerender(
      <HierarchyPanel
        transport={transport}
        projectId={OTHER_PROJECT}
        enabled
        attempt={0}
        onRefresh={() => {}}
      />,
    );
    await screen.findByText("Aucun événement récent.");
    act(() => {
      transport.pushNotification({ kind: "events", events: [ASSIGNMENT], cursor: CURSOR });
    });
    expect(screen.queryByRole("button", { name: /Tâche affectée/i })).toBeNull();
  });

  it("garde la réaffectation incertaine pendant la relecture et accepte uniquement son reçu courant", async () => {
    const user = userEvent.setup();
    let lineage = "historical";
    const transport = new FixtureTransport({
      queries: {
        ListAgents: okQuery({ items: AGENTS }),
        GetAgent: okQuery({ agent_id: WORKER, project_id: PROJECT, revision: 6 }),
        ListInvocations: okQuery({ items: [] }),
        DiscoverTerminals: okQuery({ items: [] }),
        ListMissions: okQuery({
          items: [
            { mission_id: MISSION, project_id: PROJECT, title: "Mission Atlas", revision: 1 },
          ],
        }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
        GetCommandReceipt: ({ payload }) =>
          okQuery({
            lineage_status: lineage,
            receipt: okReceipt(String(payload.command_id), WORKER, "accepted", 7),
          }),
      },
      commands: {
        RequestAgentReassignment: () =>
          Promise.reject(Object.assign(new Error("Coupure"), { code: "OutcomeUnknown" })),
      },
    });
    const refresh = () => {};
    const pane = render(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={0}
        onRefresh={refresh}
      />,
    );
    const worker = await screen.findByRole("button", { name: "Inspecter Exécutant 1 — N" });
    await user.click(worker);
    await user.click(screen.getByText("Préparer une réaffectation"));
    await user.click(await screen.findByRole("button", { name: /Afficher les choix/ }));
    await user.click(await screen.findByRole("option", { name: /Mission Atlas/ }));
    await user.click(screen.getByRole("button", { name: "Réaffecter au point sûr" }));
    const feedback = screen.getByTestId("hierarchy-command-feedback");
    await within(feedback).findByText(/Issue inconnue — réconciliation requise/i);

    transport.hold("ListAgents");
    pane.rerender(
      <HierarchyPanel
        transport={transport}
        projectId={PROJECT}
        enabled
        attempt={1}
        onRefresh={refresh}
      />,
    );
    expect(screen.getByRole("heading", { name: "Exécutant 1" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Réaffecter au point sûr" })).toBeDisabled();
    const check = screen.getByRole("button", { name: /Inspecter le reçu/ });
    await user.click(check);
    expect(feedback).toHaveTextContent(/historical/i);
    expect(feedback).toHaveTextContent(/Issue inconnue/i);
    lineage = "current";
    await user.click(check);
    expect(await within(feedback).findByText("Action acceptée")).toBeVisible();
    expect(transport.commands("RequestAgentReassignment")).toHaveLength(1);
    await act(async () => {
      await transport.release("ListAgents");
    });
    await user.click(screen.getByRole("button", { name: "Fermer le détail" }));
    expect(worker).toHaveFocus();
  });

  it("lit le contexte après choix d’une exécution avec son identifiant réel", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery({ items: [{ project_id: PROJECT, name: "Atlas" }] }),
        ListAgents: okQuery({ items: AGENTS }),
        ListMissions: okQuery({
          items: [{ mission_id: MISSION, project_id: PROJECT, revision: 1 }],
        }),
        ListInvocations: okQuery({
          items: [{ invocation_id: INVOCATION, agent_id: WORKER, revision: 2, state: "running" }],
        }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
        GetContextManifest: okQuery({ manifest_id: "contenu", selection: "incluse" }),
      },
    });
    render(<AgentsSpace transport={transport} />);
    await waitFor(() => {
      expect(transport.queries("ListMissions")).toHaveLength(1);
    });
    expect(transport.queries("GetContextManifest")).toHaveLength(0);
    await user.click(screen.getByText("Exécutions et commandes d’agent"));
    await waitFor(() => {
      expect(transport.queries("GetContextManifest")[0]?.request).toEqual({
        project_id: PROJECT,
        payload: { invocation_id: INVOCATION },
      });
    });
  });

  it("ouvre un nouveau fil et lit le message conservé par GetConversation", async () => {
    const user = userEvent.setup();
    let conversationId: string | null = null;
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery({ items: [{ project_id: PROJECT, name: "Atlas" }] }),
        ListAgents: okQuery({ items: [] }),
        ListAlerts: okQuery({ items: [] }),
        ListMissions: okQuery({
          items: [{ mission_id: MISSION, project_id: PROJECT, revision: 1 }],
        }),
        ListConversations: () =>
          okQuery({
            items: conversationId
              ? [
                  {
                    conversation_id: conversationId,
                    mission_id: MISSION,
                    title: "",
                    created_at_ms: Date.UTC(2026, 11, 4, 19, 33, 45),
                    revision: 1,
                  },
                ]
              : [],
          }),
        GetConversation: () =>
          okQuery({
            messages: [
              {
                message_id: "msg-1",
                author: "uid:0",
                body: "Point d’avancement",
                visible_to_n2: true,
              },
            ],
          }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
      },
      commands: {
        SendHumanMessage: ({ command_id, aggregate_id }) => {
          conversationId = aggregate_id;
          return okReceipt(command_id, aggregate_id, "completed", 1);
        },
      },
    });
    render(<MissionsSpace transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Mission 1 · Atlas" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Voir les échanges" }));
    expect(transport.queries("ListConversations")[0]?.request.payload).toEqual({
      mission_id: MISSION,
    });
    await user.click(screen.getByRole("button", { name: "Commencer un fil" }));
    await user.type(screen.getByRole("textbox", { name: "Message humain" }), "Point d’avancement");
    await user.click(screen.getByRole("button", { name: "Fermer les échanges" }));
    expect(screen.queryByRole("textbox", { name: "Message humain" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Voir les échanges" }));
    expect(screen.getByRole("textbox", { name: "Message humain" })).toHaveValue(
      "Point d’avancement",
    );
    await user.click(screen.getByRole("button", { name: "Envoyer le message" }));
    expect(await screen.findByText("Point d’avancement")).toBeVisible();
    const conversationField = screen.getByRole("combobox", { name: "Conversation" });
    expect(conversationField).toHaveProperty("value", expect.stringMatching(/^Fil du .+2026/));
    await user.click(screen.getByRole("button", { name: /Afficher les choix Conversation/ }));
    expect(
      await screen.findByRole("option", { name: /Fil du .+2026/, selected: true }),
    ).toBeVisible();
    await user.keyboard("{Escape}");
    expect(screen.getByText("Utilisateur local")).toBeVisible();
    expect(screen.getByText("uid:0")).not.toBeVisible();
    await user.click(screen.getByText("Détails du message"));
    expect(screen.getByText("uid:0")).toBeVisible();
    expect(transport.commands("SendHumanMessage")[0]?.request).toMatchObject({
      project_id: PROJECT,
      expected_revision: 0,
      payload: { body: "Point d’avancement", mission_id: MISSION },
    });
    expect(transport.queries("GetConversation")[0]?.request.payload).toMatchObject({
      conversation_id: conversationId,
    });
  });

  it("ouvre une arête de dépendance orientée et permet de rejoindre la mission projetée", async () => {
    const user = userEvent.setup();
    const dependency = "00000000-0000-4000-8000-000000000105";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery({ items: [{ project_id: PROJECT, name: "Atlas" }] }),
        ListAgents: okQuery({ items: [] }),
        ListAlerts: okQuery({ items: [] }),
        ListMissions: okQuery({
          items: [
            { mission_id: MISSION, project_id: PROJECT, title: "Préparation", revision: 1 },
            { mission_id: DESTINATION, project_id: PROJECT, title: "Livraison", revision: 2 },
          ],
        }),
        ListDependencies: ({ payload }) =>
          okQuery({
            items:
              payload.producer_mission_id === MISSION
                ? [
                    {
                      dependency_id: dependency,
                      project_id: PROJECT,
                      producer_mission_id: MISSION,
                      consumer_mission_id: DESTINATION,
                      state: "pending",
                    },
                  ]
                : [],
          }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
      },
    });
    render(<MissionsSpace transport={transport} />);
    await screen.findByDisplayValue("Préparation");
    await user.click(screen.getByText("Dépendances de la mission"));
    const link = await screen.findByRole("button", {
      name: "Dépendance de Préparation à Livraison",
    });
    link.focus();
    await user.keyboard("{Enter}");
    const inspector = screen.getByRole("region", { name: "Détail de la dépendance" });
    expect(
      within(inspector).getByRole("heading", { name: "Préparation → Livraison" }),
    ).toBeVisible();
    await user.click(within(inspector).getByRole("button", { name: "Voir Livraison" }));
    expect(screen.getByRole("combobox", { name: "Mission" })).toHaveValue("Livraison");
  });
});
