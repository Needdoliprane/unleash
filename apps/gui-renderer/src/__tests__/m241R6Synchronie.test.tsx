// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { OverviewProjectControls } from "../spaces/OverviewProjectControls";
import { StudioSpace } from "../spaces/StudioSpace";
import { FixtureTransport } from "../test/fixtureTransport";
import type { GuiCommandInput } from "../ipc/types";

const BASE_PROJECT = {
  id: "00000000-0000-4000-8000-000000000101",
  name: "Atlas",
  description: "Source",
  revision: 1,
  weight: 1,
  primaryRootPath: null,
  sources: [],
  repositories: [],
};
const CURSOR = { stream_id: BASE_PROJECT.id, sequence: 1 };

function makeReceipt({ command_id, aggregate_id }: GuiCommandInput) {
  return {
    command_id,
    aggregate_id,
    state: "completed" as const,
    receipt_id: BASE_PROJECT.id,
    new_revision: 2,
    operation_id: null,
    accepted_at: "2026-12-17T17:00:00Z",
    event_cursor: CURSOR,
  };
}

function makeOverviewView(transport: FixtureTransport, active = BASE_PROJECT, attempt = 0) {
  const projectsDir = {
    projectsRead: { state: "ready" as const, data: [active] },
    projects: [active],
    selectedProjectId: active.id,
    selectedProject: active,
    isGlobal: false,
    selectedWorkspaceId: null,
    selectedWorkspaceRepoId: null,
    selectedWorktreeId: null,
    setSelectedProjectId: vi.fn(),
  };
  return (
    <OverviewProjectControls
      transport={transport}
      projectsDir={projectsDir}
      effectiveAttempt={attempt}
      isLoaded={true}
      focusRequest={null}
      refresh={vi.fn()}
      onMutation={undefined}
    />
  );
}

describe("M241 185-R6 — Synchronie des formulaires et registre (FIAB-1326..1331)", () => {
  it("FIAB-1326 : préserve le texte retapé pendant une création et vide la seule saisie acquittée", async () => {
    const results: string[] = [];
    for (const [operation, label, form] of [
      ["CreateProject", "Nom du projet", "Création de projet"],
      ["CreateGoal", "Titre de l’objectif", "Création d’un objectif"],
    ] as const) {
      const transport = new FixtureTransport({
        queries: { ListGoals: { request_id: BASE_PROJECT.id, result: [] } },
        commands: { CreateProject: makeReceipt, CreateGoal: makeReceipt },
      });
      const view = render(makeOverviewView(transport));
      const input = screen.getByLabelText<HTMLInputElement>(label);
      for (const next of [null, "Autre", "Premier"]) {
        fireEvent.change(input, { target: { value: "Premier" } });
        transport.hold(operation);
        fireEvent.submit(screen.getByRole("form", { name: form }));
        expect(
          transport.commands(operation).at(-1)?.request.payload[
            operation === "CreateProject" ? "name" : "title"
          ],
        ).toBe("Premier");
        if (next !== null) {
          fireEvent.change(input, { target: { value: "" } });
          fireEvent.change(input, { target: { value: next } });
        }
        await act(() => transport.release(operation));
        results.push(input.value);
      }
      expect(transport.commands(operation)).toHaveLength(3);
      view.unmount();
    }
    expect(results).toEqual(["", "Autre", "Premier", "", "Autre", "Premier"]);
  });

  it("FIAB-1327 : conserve la protection des champs retouchés pendant l’envoi d’une révision", async () => {
    // 1. Projet : nom retouché pendant l'envoi survit à la relecture distante, description/poids se synchronisent.
    const transport = new FixtureTransport({
      stream: { cursor: CURSOR },
      queries: { ListGoals: { request_id: BASE_PROJECT.id, result: [] } },
      commands: { ReviseProject: makeReceipt },
    });
    const view = render(makeOverviewView(transport));
    fireEvent.click(screen.getByRole("button", { name: "Modifier le nom ou le mandat" }));
    const nameInput = screen.getByLabelText<HTMLInputElement>("Nom mis à jour du projet");
    const descInput = screen.getByLabelText<HTMLInputElement>("Description du projet");
    const weightInput = screen.getByLabelText<HTMLInputElement>("Poids (1..10)");

    fireEvent.change(nameInput, { target: { value: "Version 1 locale" } });
    transport.hold("ReviseProject");
    fireEvent.click(screen.getByRole("button", { name: "Enregistrer projet" }));
    fireEvent.change(nameInput, { target: { value: "Version 2 locale" } });
    await act(() => transport.release("ReviseProject"));

    const remoteProject = {
      ...BASE_PROJECT,
      revision: 3,
      name: "Version 3",
      description: "Description distante",
      weight: 7,
    };
    view.rerender(makeOverviewView(transport, remoteProject, 1));
    expect(nameInput.value).toBe("Version 2 locale");
    expect(descInput.value).toBe("Description distante");
    expect(weightInput.value).toBe("7");
    view.unmount();

    // 2. Objectif : référence retouchée pendant l'envoi survit, politique non retouchée se synchronise.
    let goalRevision = {
      goal_id: "00000000-0000-4000-8000-000000000201",
      project_id: BASE_PROJECT.id,
      title: "Alpha",
      revision: 1,
      definition_ref: "mandat-v1",
      completion_policy: "human",
    };
    const goalTransport = new FixtureTransport({
      stream: { cursor: CURSOR },
      queries: {
        ListGoals: () => ({ request_id: BASE_PROJECT.id, result: [goalRevision] }),
      },
      commands: { ReviseGoal: makeReceipt },
    });
    const goalView = render(makeOverviewView(goalTransport, BASE_PROJECT, 0));
    await screen.findByText("Alpha");
    fireEvent.click(screen.getByRole("button", { name: "Modifier le nom ou le mandat" }));
    const defInput = screen.getByLabelText<HTMLInputElement>("Référence définition / mandat");
    const policySelect = screen.getByLabelText<HTMLSelectElement>("Politique de clôture");

    fireEvent.change(defInput, { target: { value: "mandat-local-1" } });
    goalTransport.hold("ReviseGoal");
    fireEvent.click(screen.getByRole("button", { name: "Enregistrer l’objectif" }));
    fireEvent.change(defInput, { target: { value: "Version 3 locale" } });
    await act(() => goalTransport.release("ReviseGoal"));

    goalRevision = {
      ...goalRevision,
      revision: 2,
      definition_ref: "Version 2",
      completion_policy: "mechanical",
    };
    goalView.rerender(makeOverviewView(goalTransport, BASE_PROJECT, 1));
    await act(async () => {
      await Promise.resolve();
    });
    expect(defInput.value).toBe("Version 3 locale");
    expect(policySelect.value).toBe("mechanical");
    goalView.unmount();
  });

  it("FIAB-1328 : associe le motif de révision au seul objectif choisi et le retrouve au retour", async () => {
    const user = userEvent.setup();
    const goals = ["Alpha", "Bêta"].map((title, i) => ({
      title,
      project_id: BASE_PROJECT.id,
      revision: 1,
      definition_ref: `mandat-${title}`,
      goal_id: `00000000-0000-4000-8000-00000000020${String(i)}`,
    }));
    const transport = new FixtureTransport({
      stream: { cursor: CURSOR },
      queries: { ListGoals: { request_id: BASE_PROJECT.id, result: goals } },
      commands: { ReviseGoal: makeReceipt },
    });
    render(makeOverviewView(transport));
    await screen.findByText("Alpha");
    await user.click(screen.getByRole("button", { name: "Modifier le nom ou le mandat" }));
    const reason = screen.getByLabelText<HTMLInputElement>("Motif de la révision");
    const defaultReason = reason.value;
    fireEvent.change(reason, { target: { value: "Motif réservé à Alpha" } });

    async function pick(title: string) {
      await user.click(
        screen.getByRole("button", { name: "Afficher les choix Objectif sélectionné" }),
      );
      await user.click(await screen.findByRole("option", { name: title }));
    }

    await pick("Bêta");
    await user.click(screen.getByRole("button", { name: "Enregistrer l’objectif" }));
    const sent = transport.commands("ReviseGoal")[0]?.request;
    expect(sent?.aggregate_id).toBe(goals[1]?.goal_id);
    expect(sent?.payload.definition_ref).toBe("mandat-Bêta");
    fireEvent.change(reason, { target: { value: "Motif Bêta" } });
    await pick("Alpha");
    expect([sent?.payload.reason, reason.value]).toEqual([defaultReason, "Motif réservé à Alpha"]);
  });

  it("FIAB-1329 : rattache une réponse de conflit au projet ou à l’objectif effectivement envoyé", async () => {
    const beta = { ...BASE_PROJECT, id: "00000000-0000-4000-8000-000000000102", name: "Bêta" };
    const results: Array<[string, boolean, boolean]> = [];
    for (const active of [BASE_PROJECT, beta]) {
      const transport = new FixtureTransport({
        stream: { cursor: CURSOR },
        queries: { ListGoals: { request_id: BASE_PROJECT.id, result: [] } },
        commands: {
          ReviseProject: () =>
            Promise.reject(
              Object.assign(new Error("Conflit de révision"), { code: "RevisionConflict" }),
            ),
        },
      });
      const view = render(makeOverviewView(transport));
      fireEvent.click(screen.getByRole("button", { name: "Modifier le nom ou le mandat" }));
      const name = screen.getByLabelText<HTMLInputElement>("Nom mis à jour du projet");
      fireEvent.change(name, { target: { value: "Alpha modifié" } });
      transport.hold("ReviseProject");
      fireEvent.click(screen.getByRole("button", { name: "Enregistrer projet" }));
      expect(transport.commands("ReviseProject")[0]?.request.aggregate_id).toBe(BASE_PROJECT.id);
      if (active === beta) {
        view.rerender(makeOverviewView(transport, beta));
        fireEvent.change(name, { target: { value: "Bêta local" } });
      }
      await act(() => transport.release("ReviseProject"));
      results.push([
        name.value,
        Boolean(screen.queryByTestId("revise-conflict-compare")),
        Boolean(screen.queryByRole("button", { name: "Adopter la révision serveur" })),
      ]);
      view.unmount();
    }

    const user = userEvent.setup();
    const goals = ["Alpha", "Bêta"].map((title, i) => ({
      title,
      project_id: BASE_PROJECT.id,
      revision: 1,
      definition_ref: `mandat-${title}`,
      goal_id: `00000000-0000-4000-8000-00000000020${String(i)}`,
    }));
    const transport = new FixtureTransport({
      stream: { cursor: CURSOR },
      queries: { ListGoals: { request_id: BASE_PROJECT.id, result: goals } },
      commands: {
        ReviseGoal: () =>
          Promise.reject(
            Object.assign(new Error("Conflit de révision"), { code: "RevisionConflict" }),
          ),
      },
    });
    render(makeOverviewView(transport));
    await screen.findByText("Alpha");
    await user.click(screen.getByRole("button", { name: "Modifier le nom ou le mandat" }));
    transport.hold("ReviseGoal");
    await user.click(screen.getByRole("button", { name: "Enregistrer l’objectif" }));
    expect(transport.commands("ReviseGoal")[0]?.request.aggregate_id).toBe(goals[0]?.goal_id);
    await user.click(
      screen.getByRole("button", { name: "Afficher les choix Objectif sélectionné" }),
    );
    await user.click(await screen.findByRole("option", { name: "Bêta" }));
    await act(() => transport.release("ReviseGoal"));
    results.push([
      screen.getByLabelText<HTMLInputElement>("Référence définition / mandat").value,
      Boolean(screen.queryByTestId("revise-conflict-compare")),
      Boolean(screen.queryByRole("button", { name: "Adopter la révision serveur" })),
    ]);
    expect(results).toEqual([
      ["Alpha modifié", true, true],
      ["Bêta local", false, false],
      ["mandat-Bêta", false, false],
    ]);
  });

  it("FIAB-1330 : ne rattache jamais une inspection retardée à une autre commande ou à une lecture obsolète", async () => {
    const results: boolean[] = [];
    for (const shouldFail of [false, true]) {
      for (const next of [false, true]) {
        const unknown = () =>
          Promise.reject(
            Object.assign(new Error("Attente de confirmation"), { code: "OutcomeUnknown" }),
          );
        const transport = new FixtureTransport({
          stream: { cursor: CURSOR },
          commands: { CreateProject: unknown, CreateGoal: unknown },
          queries: {
            ListGoals: { request_id: BASE_PROJECT.id, result: [] },
            GetCommandReceipt: ({ payload }) =>
              shouldFail
                ? Promise.reject(new Error("Erreur de la première lecture"))
                : {
                    request_id: BASE_PROJECT.id,
                    result: {
                      receipt: {
                        command_id: payload.command_id,
                        state: "completed",
                        new_revision: 77,
                      },
                    },
                  },
          },
        });
        const view = render(makeOverviewView(transport));
        fireEvent.change(screen.getByLabelText("Nom du projet"), { target: { value: "Exemple" } });
        fireEvent.submit(screen.getByRole("form", { name: "Création de projet" }));
        transport.hold("GetCommandReceipt");
        fireEvent.click(await screen.findByRole("button", { name: "Inspecter le reçu" }));
        const first = transport.commands("CreateProject")[0]?.request.command_id;
        expect(first).toBeTruthy();
        expect(transport.queries("GetCommandReceipt")[0]?.request.payload.command_id).toBe(first);
        if (next) {
          fireEvent.change(screen.getByLabelText("Titre de l’objectif"), {
            target: { value: "Livrer" },
          });
          fireEvent.submit(screen.getByRole("form", { name: "Création d’un objectif" }));
          await screen.findByRole("button", { name: "Inspecter le reçu" });
          expect(transport.commands("CreateGoal")[0]?.request.command_id).not.toBe(first);
        }
        await act(() => transport.release("GetCommandReceipt"));
        const note = screen.getByTestId("overview-command-feedback");
        expect(note).toHaveTextContent(next ? "CreateGoal" : "CreateProject");
        results.push(Boolean(screen.queryByText("Reçu relu")));
        view.unmount();
      }
    }

    let release = () => {};
    let reads = 0;
    const transport = new FixtureTransport({
      stream: { cursor: CURSOR },
      commands: { CreateProject: () => Promise.reject(new Error("Attente du reçu")) },
      queries: {
        ListGoals: { request_id: BASE_PROJECT.id, result: [] },
        GetCommandReceipt: ({ payload }) =>
          ++reads === 1
            ? new Promise((_resolve, reject) => {
                release = () => {
                  reject(new Error("Erreur ancienne"));
                };
              })
            : {
                request_id: BASE_PROJECT.id,
                result: {
                  receipt: {
                    command_id: payload.command_id,
                    state: "completed",
                    new_revision: 77,
                  },
                },
              },
      },
    });
    render(makeOverviewView(transport));
    fireEvent.change(screen.getByLabelText("Nom du projet"), { target: { value: "Exemple" } });
    fireEvent.submit(screen.getByRole("form", { name: "Création de projet" }));
    const inspect = await screen.findByRole("button", { name: "Inspecter le reçu" });
    fireEvent.click(inspect);
    fireEvent.click(inspect);
    await screen.findByText("Reçu relu");
    expect(reads).toBe(2);
    await act(async () => {
      release();
      await Promise.resolve();
    });
    results.push(Boolean(screen.queryByText("Erreur ancienne")));
    expect(results).toEqual([true, false, true, false, false]);
  });

  it("FIAB-1331 : garde la version et la portée de compétence cohérentes après actualisation du registre", async () => {
    const projectId = BASE_PROJECT.id;
    const requestId = "00000000-0000-4000-8000-000000000102";
    const results: Array<[number, number, unknown]> = [];
    for (const targetVersion of [1, 4, 9, 3]) {
      const kind = targetVersion === 3 ? "global" : "project";
      const owner = kind === "project" ? projectId : "global";
      const user = userEvent.setup();
      let version = 1;
      const transport = new FixtureTransport({
        queries: {
          SearchSkills: () => ({
            request_id: requestId,
            result: {
              items: [
                {
                  id: "skill.relecture",
                  scope_kind: kind,
                  namespace: owner,
                  status: "published",
                  version,
                },
              ],
            },
          }),
          SearchRoles: { request_id: requestId, result: [] },
        },
        commands: {
          CreateRoleDraft: ({ command_id, aggregate_id }) => ({
            command_id,
            aggregate_id,
            state: "completed",
            receipt_id: requestId,
            new_revision: 1,
            operation_id: null,
            accepted_at: "2026-12-17T17:00:00Z",
            event_cursor: { stream_id: requestId, sequence: 1 },
          }),
        },
      });
      const mounted = render(<StudioSpace transport={transport} projectId={projectId} />);
      await screen.findByText("skill.relecture", { selector: "strong" });
      await user.click(screen.getByText("Nouveau rôle", { selector: "summary" }));
      await user.click(screen.getByRole("combobox", { name: "Compétence associée" }));
      await user.keyboard("{ArrowDown}");
      await user.click(await screen.findByRole("option", { name: "skill.relecture" }));
      version = targetVersion;
      await user.click(screen.getByRole("button", { name: "Actualiser le registre" }));
      await screen.findByText(new RegExp(`Version ${String(targetVersion)} ·`));
      await user.click(screen.getByRole("button", { name: "Créer le brouillon de rôle" }));
      const payload = transport.commands("CreateRoleDraft")[0]?.request.payload;
      if (!payload) throw new Error("Commande de création manquante");
      expect(payload.skills).toEqual([
        `skill:${kind}:${owner}:skill.relecture@${String(targetVersion)}`,
      ]);
      const doc = JSON.parse(String(payload.content)) as {
        entry_skill: { id: string; scope: unknown; version: number };
        skills: unknown[];
      };
      expect(doc.entry_skill.id).toBe("skill.relecture");
      expect(doc.skills).toEqual([doc.entry_skill]);
      results.push([targetVersion, doc.entry_skill.version, doc.entry_skill.scope]);
      mounted.unmount();
    }
    const local = { kind: "project", owner_id: projectId };
    expect(results).toEqual([
      [1, 1, local],
      [4, 4, local],
      [9, 9, local],
      [3, 3, { kind: "global", owner_id: null }],
    ]);
  });
});
