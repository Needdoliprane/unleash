// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { WorkflowRunCreateForm } from "../components/WorkflowRunCreateForm";
import type { GuiCommandInput, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const project = "00000000-0000-4000-8000-000000000101";
const otherProject = "00000000-0000-4000-8000-000000000102";
const mission = "00000000-0000-4000-8000-000000000103";
const otherMission = "00000000-0000-4000-8000-000000000104";
const version = "00000000-0000-4000-8000-000000000105";
const scope = `sha256:${"a".repeat(64)}`;
const digest = `sha256:${"b".repeat(64)}`;

const publication = {
  workflow_id: "revue.du.projet",
  workflow_version_id: version,
  version: 2,
  digest,
  status: "published",
};

const mandate = {
  mission_id: mission,
  title: "Relire les livrables",
  project_id: project,
  owner_kind: "user",
  state: "active",
  revision: 1,
};

const assignment = {
  event_type: "MissionAssigned",
  aggregate_id: mission,
  aggregate_revision: 1,
  project_id: project,
  payload: { scope_ref: scope },
};

function response(result: unknown): QueryResponse {
  return { request_id: version, watermark: null, result };
}

async function openPreparation(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByText(/^Préparer (une exécution|un run)$/u));
}

it("utilise la version publiée et le périmètre exact de la mission sans saisie technique", async () => {
  const user = userEvent.setup();
  const onConfirmed = vi.fn();
  const onConsult = vi.fn();
  let created: GuiCommandInput | undefined;
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: response({ items: [publication, { ...publication, status: "revoked" }] }),
      ListMissions: response({
        items: [mandate, { ...mandate, mission_id: otherMission, state: "paused" }],
      }),
      SearchEvents: response({ items: [assignment] }),
      GetRun: ({ payload }) => {
        expect(payload.run_id).toBe(created?.aggregate_id);
        return response({
          project_id: project,
          mission_id: mission,
          run_id: payload.run_id,
          workflow_version_id: version,
          definition_hash: digest,
          purpose: "operational",
          plan: {
            mission_id: mission,
            mission_revision: mandate.revision,
            scope_manifest_hash: scope,
          },
        });
      },
    },
    commands: {
      CreateRun: (request) => {
        created = request;
        return {
          command_id: request.command_id,
          aggregate_id: request.aggregate_id,
          receipt_id: version,
          accepted_at: "2026-12-04T20:00:00Z",
          new_revision: 1,
          operation_id: null,
          event_cursor: { stream_id: project, sequence: 2 },
          state: "completed",
          result_ref: null,
        };
      },
    },
  });
  render(
    <WorkflowRunCreateForm
      projectId={project}
      transport={transport}
      onConfirmed={onConfirmed}
      onConsult={onConsult}
    />,
  );
  await openPreparation(user);
  await screen.findByText("Périmètre de la mission repris");
  expect(screen.getByRole("combobox", { name: "Version publiée" })).toHaveValue(
    "Revue du projet · v2",
  );
  expect(screen.getByRole("combobox", { name: "Mission" })).toHaveValue("Relire les livrables");
  expect(screen.queryByRole("textbox", { name: /Empreinte|Identifiant/u })).toBeNull();
  const rationale = screen.getByRole("textbox", { name: "Motif de sélection" });
  expect(rationale).toHaveValue("Exécuter Revue du projet · v2 pour « Relire les livrables »");
  await user.clear(rationale);
  await user.type(rationale, "Préparer une revue avant livraison");
  await user.click(screen.getByRole("button", { name: "Préparer l’exécution" }));
  await screen.findByRole("region", { name: "Run créé" });

  expect(transport.queries("SearchEvents")).toHaveLength(1);
  expect(transport.queries("SearchEvents")[0]?.request).toMatchObject({
    project_id: project,
    payload: { event_type: "MissionAssigned", aggregate_id: mission },
  });
  expect(transport.commands("CreateRun")).toHaveLength(1);
  expect(created).toMatchObject({
    project_id: project,
    expected_revision: 0,
    payload: {
      mission_id: mission,
      source: { kind: "workflow_version", id: publication.workflow_id, version: 2, digest },
      purpose: "operational",
      selection_reason: "Préparer une revue avant livraison",
      scope_ref: scope,
    },
  });
  await waitFor(() => {
    expect(onConfirmed).toHaveBeenCalledOnce();
  });
  await user.click(screen.getByRole("button", { name: "Consulter le run créé" }));
  expect(onConsult).toHaveBeenCalledWith(created?.aggregate_id);
  expect(transport.commands("StartRun")).toHaveLength(0);
});

it.each([
  { label: "une révision ancienne", assignments: [{ ...assignment, aggregate_revision: 0 }] },
  { label: "un autre projet", assignments: [{ ...assignment, project_id: otherProject }] },
  { label: "une autre mission", assignments: [{ ...assignment, aggregate_id: otherMission }] },
  { label: "une mission sans périmètre", assignments: [{ ...assignment, payload: {} }] },
])("demande un mandat utilisable après $label", async ({ assignments }) => {
  const user = userEvent.setup();
  const onOpenMissions = vi.fn();
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: response({ items: [publication] }),
      ListMissions: response({ items: [mandate] }),
      SearchEvents: response({ items: assignments }),
    },
  });
  render(
    <WorkflowRunCreateForm
      projectId={project}
      transport={transport}
      onConfirmed={() => {}}
      onConsult={() => {}}
      onOpenMissions={onOpenMissions}
    />,
  );
  await openPreparation(user);
  const author = await screen.findByRole("button", { name: "Ouvrir les missions" });
  expect(screen.getByRole("button", { name: "Préparer l’exécution" })).toBeDisabled();
  await user.click(author);
  expect(onOpenMissions).toHaveBeenCalledOnce();
  expect(transport.commands("CreateRun")).toHaveLength(0);
});

it("ignore une réponse de périmètre arrivée après le changement de projet", async () => {
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: response({ items: [publication] }),
      ListMissions: ({ project_id }) =>
        response({
          items: [
            {
              ...mandate,
              project_id,
              ...(project_id === otherProject
                ? { mission_id: otherMission, title: "Mission secondaire" }
                : {}),
            },
          ],
        }),
      SearchEvents: ({ project_id }) =>
        response({ items: project_id === project ? [assignment] : [] }),
    },
  });
  transport.hold("SearchEvents");
  const props = { transport, onConfirmed: vi.fn(), onConsult: vi.fn() };
  const view = render(<WorkflowRunCreateForm projectId={project} {...props} />);
  await openPreparation(user);
  await waitFor(() => {
    expect(transport.queries("SearchEvents")).toHaveLength(1);
  });

  view.rerender(<WorkflowRunCreateForm projectId={otherProject} {...props} />);
  await waitFor(() => {
    expect(transport.queries("SearchEvents")).toHaveLength(2);
  });
  await act(async () => {
    await transport.release("SearchEvents");
  });

  expect(screen.getByRole("combobox", { name: "Mission" })).toHaveValue("Mission secondaire");
  expect(screen.queryByText("Périmètre de la mission repris")).toBeNull();
  expect(screen.getByRole("button", { name: "Préparer l’exécution" })).toBeDisabled();
  expect(transport.commands("CreateRun")).toHaveLength(0);
});

it("laisse choisir une publication suivante et ne propose que les prédécesseurs terminés de la mission", async () => {
  const endRun = "00000000-0000-4000-8000-000000000106";
  const runningRun = "00000000-0000-4000-8000-000000000107";
  const otherRun = "00000000-0000-4000-8000-000000000108";
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: ({ payload }) =>
        payload.opaque_cursor === "off:100"
          ? response({ items: [publication] })
          : response({
              items: [{ ...publication, workflow_version_id: otherRun, version: 1 }],
              next_cursor: "off:100",
            }),
      ListMissions: response({ items: [mandate] }),
      SearchEvents: response({ items: [assignment] }),
      ListRuns: response({
        project_id: project,
        items: [
          { mission_id: mission, run_id: endRun, state: "failed" },
          { mission_id: mission, run_id: runningRun, state: "running" },
          { mission_id: otherMission, run_id: otherRun, state: "succeeded" },
        ],
      }),
    },
    commands: {
      CreateRun: () => {
        throw Object.assign(new Error("Périmètre modifié"), {
          code: "InvalidArgument",
          retry_class: "never",
        });
      },
    },
  });
  render(
    <WorkflowRunCreateForm
      projectId={project}
      transport={transport}
      onConfirmed={() => {}}
      onConsult={() => {}}
    />,
  );
  await openPreparation(user);
  await user.click(
    await screen.findByRole("button", { name: "Page suivante · versions publiées" }),
  );
  const workflow = screen.getByRole("combobox", { name: "Version publiée" });
  expect(workflow).toHaveValue("");
  await user.click(workflow);
  await user.keyboard("{ArrowDown}");
  await user.click(await screen.findByRole("option", { name: "Revue du projet · v2" }));
  await user.click(await screen.findByText("Exécution précédente (facultatif)"));
  const predecessor = await screen.findByRole("combobox", { name: "Exécution précédente" });
  await user.click(predecessor);
  await user.keyboard("{ArrowDown}");
  expect(await screen.findAllByRole("option")).toHaveLength(1);
  await user.click(screen.getByRole("option", { name: "Exécution 1 · En erreur" }));
  await user.click(screen.getByRole("button", { name: "Préparer l’exécution" }));
  await screen.findByRole("alert");
  expect(transport.commands("CreateRun")[0]?.request.payload).toMatchObject({
    source: { id: publication.workflow_id, version: publication.version, digest },
    predecessor_run_id: endRun,
  });
});

it("épingle la version automation et la révision CSV validée sans réouvrir la sélection workflow", async () => {
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListMissions: response({ items: [mandate] }),
      SearchEvents: response({ items: [assignment] }),
    },
  });
  render(
    <WorkflowRunCreateForm
      projectId={project}
      transport={transport}
      onConsult={() => {}}
      onConfirmed={() => {}}
      automationSource={{
        id: "av-published",
        version: 3,
        digest,
        mode: "replay",
        dataRevisionRef: "dr-repaired",
        workflowVersionId: version,
        workflowDigest: digest,
        label: "Rapprochement validé",
      }}
    />,
  );
  await openPreparation(user);
  await screen.findByText("Périmètre de la mission repris");
  expect(screen.queryByRole("combobox", { name: "Version publiée" })).toBeNull();
  expect(screen.getByText("Rapprochement validé")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Préparer l’exécution" }));
  await waitFor(() => {
    expect(transport.commands("CreateRun")).toHaveLength(1);
  });
  expect(transport.commands("CreateRun")[0]?.request.payload).toMatchObject({
    mission_id: mission,
    scope_ref: scope,
    source: {
      kind: "automation_version",
      id: "av-published",
      version: 3,
      digest,
      automation_mode: "replay",
      data_revision_ref: "dr-repaired",
    },
  });
  expect(transport.queries("ListWorkflows")).toHaveLength(0);
});

it.each(["dr-repaired", "dr-other"])(
  "confirme uniquement la révision CSV épinglée, relecture %s",
  async (observedData) => {
    const user = userEvent.setup();
    const confirmed = vi.fn();
    const transport = new FixtureTransport({
      queries: {
        ListMissions: response({ items: [mandate] }),
        SearchEvents: response({ items: [assignment] }),
        GetRun: ({ payload }) =>
          response({
            run_id: payload.run_id,
            project_id: project,
            mission_id: mission,
            definition_hash: digest,
            purpose: "operational",
            workflow_version_id: version,
            plan: { mission_id: mission, mission_revision: 1, scope_manifest_hash: scope },
            automation: {
              automation_version_id: "av-published",
              data_revision_id: observedData,
              automation_mode: "replay",
            },
          }),
      },
    });
    render(
      <WorkflowRunCreateForm
        projectId={project}
        transport={transport}
        onConsult={() => {}}
        onConfirmed={confirmed}
        automationSource={{
          id: "av-published",
          version: 3,
          digest,
          mode: "replay",
          dataRevisionRef: "dr-repaired",
          workflowVersionId: version,
          workflowDigest: digest,
          label: "Rapprochement validé",
        }}
      />,
    );
    await openPreparation(user);
    await screen.findByText("Périmètre de la mission repris");
    await user.click(screen.getByRole("button", { name: "Préparer l’exécution" }));
    if (observedData === "dr-repaired") {
      await screen.findByRole("heading", { name: "Run créé" });
      await waitFor(() => {
        expect(confirmed).toHaveBeenCalledOnce();
      });
    } else {
      await screen.findByText(/Préparation non confirmée/);
      expect(confirmed).not.toHaveBeenCalled();
      expect(screen.queryByRole("heading", { name: "Run créé" })).toBeNull();
    }
    expect(transport.commands("CreateRun")).toHaveLength(1);
  },
);

it("distingue deux missions homonymes par leur référence exacte", async () => {
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: response({ items: [publication] }),
      ListMissions: response({ items: [mandate, { ...mandate, mission_id: otherMission }] }),
      SearchEvents: response({ items: [{ ...assignment, aggregate_id: otherMission }] }),
    },
  });
  render(
    <WorkflowRunCreateForm
      projectId={project}
      transport={transport}
      onConsult={() => {}}
      onConfirmed={() => {}}
    />,
  );
  await openPreparation(user);
  const picker = await screen.findByRole("combobox", { name: "Mission" });
  await user.type(picker, otherMission);
  await user.keyboard("{ArrowDown}{Enter}");
  await screen.findByText("Périmètre de la mission repris");
  await user.click(screen.getByRole("button", { name: "Préparer l’exécution" }));
  expect(transport.commands("CreateRun")[0]?.request.payload.mission_id).toBe(otherMission);
  expect(transport.commands("CreateRun")[0]?.request.payload).not.toHaveProperty("inputs");
});

it("transmet CreateRun.inputs en JSON objet pour for_each et rejette un JSON invalide (BUG-M86-02)", async () => {
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: response({ items: [publication] }),
      ListMissions: response({ items: [mandate] }),
      SearchEvents: response({ items: [assignment] }),
    },
  });
  render(
    <WorkflowRunCreateForm
      projectId={project}
      transport={transport}
      onConsult={() => {}}
      onConfirmed={() => {}}
    />,
  );
  await openPreparation(user);
  await screen.findByText("Périmètre de la mission repris");
  await user.click(screen.getByText("Données d’entrée (facultatif)"));
  const field = screen.getByTestId("workflow-run-inputs-json");
  const submitBtn = screen.getByRole("button", { name: "Préparer l’exécution" });

  await user.click(field);
  await user.paste("[1,2]");
  expect(screen.getByRole("alert")).toHaveTextContent(/objet JSON/i);
  expect(submitBtn).toBeDisabled();

  await user.clear(field);
  await user.paste('{"items": ["lot-1", "lot-2"]}');
  expect(screen.queryByRole("alert")).toBeNull();
  expect(submitBtn).toBeEnabled();

  await user.click(submitBtn);
  expect(transport.commands("CreateRun")[0]?.request.payload.inputs).toEqual({
    items: ["lot-1", "lot-2"],
  });
});
