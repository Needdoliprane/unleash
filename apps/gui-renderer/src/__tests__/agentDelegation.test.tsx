// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { AgentDelegationForm } from "../spaces/AgentDelegationForm";
import { AgentsSpace } from "../spaces/AgentsSpace";
import { useSpaceCommand } from "../spaces/shared";
import { HierarchyDiagram } from "../components/HierarchyDiagram";
import { toHierarchyAgents } from "../components/hierarchyData";
import type { AgentNode, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000101";
const MISSION = "00000000-0000-4000-8000-000000000102";
const PARENT = "00000000-0000-4000-8000-000000000103";
const ROLE = "00000000-0000-4000-8000-000000000104";
const STREAM = "00000000-0000-4000-8000-000000000105";
const scope = "sha256:" + "a".repeat(64);
const reply = (result: unknown): QueryResponse => ({
  request_id: STREAM,
  watermark: { stream_id: STREAM, sequence: 1 },
  result,
});
const mission = {
  id: MISSION,
  projectId: PROJECT,
  title: "Livrer Atlas",
  state: "active",
  revision: 7,
  ownerRef: "user",
  ownerEpoch: 0,
  leaderAgentId: null,
  ownerAgentId: null,
};

function Form({ transport, level }: { transport: FixtureTransport; level: AgentNode["level"] }) {
  const command = useSpaceCommand(transport);
  return (
    <AgentDelegationForm
      transport={transport}
      projectId={PROJECT}
      mission={mission}
      command={command}
      attempt={0}
      initialLevel={level}
    />
  );
}

describe("T-F014 V2 — délégation et navigation du graphe", () => {
  it("guide aussi l’ajout des niveaux vides dans une organisation déjà commencée", async () => {
    const user = userEvent.setup();
    const levels: string[] = [];
    const nodes = toHierarchyAgents([
      {
        id: PARENT,
        name: "Responsable du projet",
        level: "N+2",
        parentId: null,
        role: "",
        model: "",
        logicalState: "dormant",
        blockedReason: null,
        invocationState: "none",
        depth: 0,
        hasChildren: false,
      },
    ]);
    render(
      <HierarchyDiagram
        agents={nodes}
        selected={null}
        onSelect={() => {}}
        onCreateAgent={(level) => {
          levels.push(level);
        }}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Ajouter un agent N+1" }));
    await user.click(screen.getByRole("button", { name: "Ajouter un agent N" }));
    expect(levels).toEqual(["N+1", "N"]);
    expect(screen.queryByRole("button", { name: "Ajouter un agent N+2" })).toBeNull();
  });
  it("place le refus près du formulaire et replie les identifiants techniques", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: reply([{ project_id: PROJECT, name: "Atlas" }]),
        ListAgents: reply({ items: [] }),
        ListMissions: reply({ items: [] }),
        GetActivitySnapshot: reply({ sequence: 0, recent_events: [] }),
        ListInvocations: reply({ items: [] }),
        SearchRoles: reply({
          items: [{ id: "role.coordinate", version_id: ROLE, version: 3, status: "published" }],
        }),
      },
      commands: {
        CreateAgent: () => {
          throw Object.assign(
            new Error("scope_ref sha256:secret-technical-reference introuvable"),
            {
              code: "ContractViolation",
            },
          );
        },
      },
    });
    render(<AgentsSpace transport={transport} creationRequest={{ level: "N+2", sequence: 1 }} />);
    const roleField = await screen.findByRole("combobox", { name: "Rôle publié" });
    await user.click(within(roleField.parentElement ?? roleField).getByRole("button"));
    await user.click(await screen.findByRole("option", { name: /role.coordinate/ }));
    await user.type(screen.getByRole("textbox", { name: "Résultat attendu" }), "Organiser Atlas");
    await user.click(screen.getByRole("button", { name: "Créer l’agent de niveau N+2" }));
    const alert = await screen.findByTestId("agents-command-feedback");
    await waitFor(() => {
      expect(alert).toHaveAttribute("role", "alert");
    });
    expect(alert.closest('[aria-label="Mission de l’agent"]')).not.toBeNull();
    expect(within(alert).getByText("L’action a été refusée par le service.")).toBeVisible();
    expect(within(alert).getByText(/scope_ref sha256:/)).not.toBeVisible();
  });
  it("amorce un responsable N+2 depuis un rôle publié sans inventer de parent ou de preuve", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListAgents: reply({ items: [] }),
        SearchRoles: reply({
          items: [{ id: "role.coordinate", version_id: ROLE, version: 3, status: "published" }],
        }),
        SearchEvents: reply({ items: [] }),
      },
      commands: {
        CreateAgent: ({ command_id, aggregate_id }) => ({
          receipt_id: STREAM,
          command_id,
          aggregate_id,
          state: "accepted",
          new_revision: 1,
          accepted_at: "2026-12-05T05:00:00Z",
          operation_id: null,
          event_cursor: { stream_id: STREAM, sequence: 2 },
        }),
      },
    });
    const user = userEvent.setup();
    render(<Form transport={transport} level="N+2" />);
    expect(screen.queryByRole("combobox", { name: "Agent de rattachement" })).toBeNull();
    const roleField = screen.getByRole("combobox", { name: "Rôle publié" });
    await user.click(within(roleField.parentElement ?? roleField).getByRole("button"));
    await user.click(await screen.findByRole("option", { name: /role.coordinate/ }));
    await user.type(
      screen.getByRole("textbox", { name: "Résultat attendu" }),
      "Organiser le projet",
    );
    await user.click(screen.getByRole("button", { name: "Créer l’agent de niveau N+2" }));
    await waitFor(() => {
      expect(transport.commands("CreateAgent")).toHaveLength(1);
    });
    expect(transport.commands("CreateAgent")[0]?.request.payload).toEqual({
      mode: "bootstrap_project_leader",
      level: "N+2",
      role_binding_ref: ROLE,
      objective: "Organiser le projet",
    });
  });
  it.each(["N+2", "N+1", "N"] as const)(
    "transmet le niveau %s et les références publiques exactes au daemon",
    async (level) => {
      const transport = new FixtureTransport({
        queries: {
          ListAgents: reply({
            items: [{ agent_id: PARENT, level: "n_plus2", state: "active", project_id: null }],
          }),
          SearchRoles: reply({
            items: [{ id: "role.coordinate", version_id: ROLE, version: 3, status: "published" }],
          }),
          SearchEvents: reply({
            items: [
              {
                payload: {
                  scope_ref: scope,
                  scope_revision: 4,
                  evidence_bundle_id: "evidence:ready",
                },
              },
            ],
          }),
        },
        commands: {
          CreateAgent: ({ command_id, aggregate_id }) => ({
            receipt_id: STREAM,
            command_id,
            aggregate_id,
            state: "accepted",
            new_revision: 1,
            accepted_at: "2026-12-05T05:00:00Z",
            operation_id: null,
            event_cursor: { stream_id: STREAM, sequence: 2 },
          }),
        },
      });
      const user = userEvent.setup();
      render(<Form transport={transport} level={level} />);
      if (level === "N+2")
        await user.click(screen.getByRole("checkbox", { name: "Créer le responsable du projet" }));
      const submit = screen.getByRole("button", { name: `Créer l’agent de niveau ${level}` });
      expect(submit).toBeDisabled();
      const parentField = await screen.findByRole("combobox", { name: "Agent de rattachement" });
      await user.click(within(parentField.parentElement ?? parentField).getByRole("button"));
      await user.click(await screen.findByRole("option", { name: /Stratège 1/ }));
      const roleField = screen.getByRole("combobox", { name: "Rôle publié" });
      await user.click(within(roleField.parentElement ?? roleField).getByRole("button"));
      await user.click(await screen.findByRole("option", { name: /role.coordinate/ }));
      await user.type(
        screen.getByRole("textbox", { name: "Résultat attendu" }),
        "Livrer la synthèse vérifiée",
      );
      expect(screen.queryByRole("combobox", { name: "Preuve à l’appui du mandat" })).toBeNull();
      expect(submit).toBeEnabled();
      await user.click(submit);
      await waitFor(() => {
        expect(transport.commands("CreateAgent")).toHaveLength(1);
      });
      expect(transport.commands("CreateAgent")[0]?.request).toMatchObject({
        project_id: PROJECT,
        expected_revision: 0,
        payload: {
          mode: "operator_delegation",
          level,
          organization_parent_id: PARENT,
          owner_agent_id: PARENT,
          mission_id: MISSION,
          mission_revision: 7,
          role_binding_ref: ROLE,
          scope_ref: scope,
          scope_revision: 4,
          objective: "Livrer la synthèse vérifiée",
        },
      });
    },
  );
  it("permet les flèches et les bornes du graphe sans déplacer la sélection", async () => {
    const nodes = (["N+2", "N+1", "N"] as const).map((level, index): AgentNode => ({
      id: String(index),
      parentId: index ? String(index - 1) : null,
      level,
      name: `Agent ${String(index)}`,
      role: "",
      model: "non renseigné",
      logicalState: "dormant",
      invocationState: "none",
      depth: index,
      hasChildren: index < 2,
      blockedReason: null,
    }));
    render(
      <HierarchyDiagram agents={toHierarchyAgents(nodes)} selected={null} onSelect={() => {}} />,
    );
    const user = userEvent.setup();
    screen.getByRole("button", { name: "Inspecter Agent 0 — N+2" }).focus();
    await user.keyboard("{ArrowRight}");
    expect(screen.getByRole("button", { name: "Inspecter Agent 1 — N+1" })).toHaveFocus();
    await user.keyboard("{End}");
    expect(screen.getByRole("button", { name: "Inspecter Agent 2 — N" })).toHaveFocus();
    await user.keyboard("{Home}");
    expect(screen.getByRole("button", { name: "Inspecter Agent 0 — N+2" })).toHaveFocus();
  });
  it("déduit l’ancêtre N+2 comme owner_agent_id lors d’une délégation sous un N+1", async () => {
    const MANAGER_N1 = "00000000-0000-4000-8000-000000000106";
    const transport = new FixtureTransport({
      queries: {
        ListAgents: reply({
          items: [
            { agent_id: PARENT, level: "n_plus2", state: "active", project_id: PROJECT },
            {
              agent_id: MANAGER_N1,
              level: "n_plus1",
              organization_parent_id: PARENT,
              state: "active",
              project_id: PROJECT,
            },
          ],
        }),
        SearchRoles: reply({
          items: [{ id: "role.exec", version_id: ROLE, version: 1, status: "published" }],
        }),
        SearchEvents: reply({
          items: [{ payload: { scope_ref: scope, scope_revision: 4 } }],
        }),
      },
      commands: {
        CreateAgent: ({ command_id, aggregate_id }) => ({
          receipt_id: STREAM,
          command_id,
          aggregate_id,
          state: "accepted",
          new_revision: 1,
          accepted_at: "2026-12-05T05:00:00Z",
          operation_id: null,
          event_cursor: { stream_id: STREAM, sequence: 2 },
        }),
      },
    });
    const user = userEvent.setup();
    render(<Form transport={transport} level="N" />);
    const parentField = await screen.findByRole("combobox", { name: "Agent de rattachement" });
    await user.click(within(parentField.parentElement ?? parentField).getByRole("button"));
    await user.click(await screen.findByRole("option", { name: /Responsable/i }));
    const roleField = screen.getByRole("combobox", { name: "Rôle publié" });
    await user.click(within(roleField.parentElement ?? roleField).getByRole("button"));
    await user.click(await screen.findByRole("option", { name: /role\.exec/i }));
    await user.type(
      screen.getByRole("textbox", { name: "Résultat attendu" }),
      "Vérifier l'isolation N+1 vers N+2",
    );
    const submit = screen.getByRole("button", { name: "Créer l’agent de niveau N" });
    expect(submit).toBeEnabled();
    await user.click(submit);
    await waitFor(() => {
      expect(transport.commands("CreateAgent")).toHaveLength(1);
    });
    expect(transport.commands("CreateAgent")[0]?.request.payload).toMatchObject({
      mode: "operator_delegation",
      level: "N",
      organization_parent_id: MANAGER_N1,
      owner_agent_id: PARENT,
      scope_ref: scope,
    });
  });
});
