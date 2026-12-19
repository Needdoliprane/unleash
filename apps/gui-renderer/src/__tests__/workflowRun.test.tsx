// SPDX-License-Identifier: Apache-2.0
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { WorkflowRunPanel, WorkflowRunViewer } from "../components/WorkflowRunPanel";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { ProjectContext } from "../ipc/projectContext";
import { FixtureTransport } from "../test/fixtureTransport";
import { App } from "../App";
import {
  executeRunControlWithRetry,
  RunControlFeedbackBanner,
  type RunControlFeedbackState,
} from "../spaces/shared";
import type {
  CommandReceipt,
  GuiCommandInput,
  GuiErrorPayload,
  GuiQueryInput,
  QueryResponse,
} from "../ipc/types";

const projectId = "00000000-0000-4000-8000-000000000009";
const runId = "00000000-0000-4000-8000-000000000010";
const definition = `sha256:${"ab".repeat(32)}`;
const bundle = `sha256:${"cd".repeat(32)}`;
const scope = `sha256:${"ef".repeat(32)}`;

const run = {
  project_id: projectId,
  run_id: runId,
  mission_id: "00000000-0000-4000-8000-000000000120",
  workflow_version_id: "workflow.feature@1",
  definition_hash: definition,
  effective_bundle_hash: bundle,
  state: "prepared",
  revision: 1,
  purpose: "operational",
  plan: null,
};
const prepared = {
  ...run,
  plan: {
    workflow_version_id: run.workflow_version_id,
    definition_hash: definition,
    scopes: { implementation: { scope_id: projectId, scope_revision: 1 } },
  },
};

function invokedWorkflowCommands(calls: ReadonlyArray<readonly unknown[]>): string[] {
  return calls
    .map(([command]) => String(command))
    .filter((command, index, list) => {
      if (command === "op_get_daemon_status" || command === "op_list_projects") {
        return index === list.indexOf(command);
      }
      return command === "op_get_run" || command === "op_create_run" || command === "op_start_run";
    });
}

function response(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: { stream_id: "00000000-0000-4000-8000-000000000002", sequence: 12 },
    result,
  };
}

function runListPage(project: string, rows: (typeof run)[], nextCursor: string | null) {
  return response({
    project_id: project,
    items: rows.map(({ run_id, mission_id, workflow_version_id, state, revision, purpose }) => ({
      run_id,
      mission_id,
      workflow_version_id,
      state,
      revision,
      purpose,
    })),
    next_cursor: nextCursor,
    coverage: { status: "complete" },
  });
}

async function chooseProject(user: ReturnType<typeof userEvent.setup>, name: string) {
  const selector = screen.getByRole("combobox", {
    name: "Projet actif",
  });
  await waitFor(() => {
    expect(selector).not.toHaveValue("");
  });
  if ((selector as HTMLInputElement).value !== name) {
    await user.clear(selector);
    await user.type(selector, name);
    await user.click(await screen.findByRole("option", { name: new RegExp(name, "u") }));
  }
  expect(selector).toHaveValue(name);
}

async function browseRuns(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  await chooseProject(user, "Atlas");
  return within(await screen.findByRole("region", { name: "Runs du projet" }));
}

async function consultRun(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  await chooseProject(user, "Atlas");
  await user.click(await screen.findByText("Ouvrir par identifiant", { exact: true }));
  await user.type(screen.getByRole("textbox", { name: "Identifiant du run" }), runId);
  await user.keyboard("{Enter}");
}

async function openTechnicalRunDetails(user: ReturnType<typeof userEvent.setup>) {
  const detail = within(await screen.findByRole("region", { name: "Détail du run" }));
  await user.click(detail.getByText("Informations techniques du run", { exact: true }));
  return detail;
}

async function fillRunPreparation(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByText("Préparer une exécution", { exact: true }));
  await user.click(await screen.findByRole("button", { name: "Mode avancé" }));
  await user.type(
    screen.getByRole("textbox", { name: "Identifiant du workflow" }),
    "workflow.feature",
  );
  await user.type(screen.getByRole("spinbutton", { name: "Numéro de version" }), "1");
  await user.type(screen.getByRole("textbox", { name: "Empreinte de la définition" }), definition);
  await user.type(
    screen.getByRole("textbox", { name: "Identifiant de la mission" }),
    run.mission_id,
  );
  await user.type(screen.getByRole("textbox", { name: "Empreinte du manifeste de portée" }), scope);
  await user.type(screen.getByRole("textbox", { name: "Motif de sélection" }), "Revue Atlas");
}

afterEach(() => {
  vi.unstubAllGlobals();
});

it("T-F014-012 (renderer) — annule un run en pause avec le contrat IPC v2", async () => {
  let state = "paused";
  const cancel = vi.fn((input: GuiCommandInput) => {
    state = "cancelled";
    return {
      receipt_id: "00000000-0000-4000-8000-000000000030",
      command_id: input.command_id,
      aggregate_id: runId,
      accepted_at: "2026-12-04T00:00:00Z",
      new_revision: 6,
      operation_id: null,
      state: "accepted",
      event_cursor: { stream_id: "00000000-0000-4000-8000-000000000002", sequence: 13 },
      result_ref: null,
    } satisfies CommandReceipt;
  });
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs") return Promise.resolve(runListPage(projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        return Promise.resolve(
          response({ ...prepared, state, revision: state === "paused" ? 3 : 7 }),
        );
      case "op_cancel_run":
        if (!("command_id" in input)) throw new Error("Commande d’annulation attendue.");
        return Promise.resolve(cancel(input));
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await user.click(await screen.findByRole("button", { name: "Annuler l’exécution" }));

  await waitFor(() => {
    expect(cancel).toHaveBeenCalledTimes(1);
  });
  const command = cancel.mock.lastCall?.[0];
  expect(command?.command_id).toMatch(/^[0-9a-f-]{36}$/u);
  expect(command).toEqual({
    command_id: command?.command_id,
    project_id: projectId,
    aggregate_id: runId,
    expected_revision: 3,
    payload: { reason: "Annulation demandée depuis la fiche du run" },
  });
  expect(await screen.findByTestId("workflow-run-state")).toHaveTextContent("Annulé");
  const feedback = screen.getByTestId("run-control-feedback");
  expect(feedback).toHaveTextContent(
    "Demande d’annulation acceptée. L’état effectif est affiché dans le détail de l’exécution.",
  );
  expect(within(feedback).queryByText(/confirmé sur/u)).not.toBeInTheDocument();
  await user.click(within(feedback).getByText("Détails de la demande"));
  expect(feedback).toHaveTextContent("révision du reçu=6");
  expect(feedback).toHaveTextContent("CancelRun");
  expect(feedback).toHaveTextContent(runId);
  const detail = await openTechnicalRunDetails(user);
  expect(detail.getByText("Révision du run").nextElementSibling).toHaveTextContent("7");
});

it("T-F005-001 (renderer) — prépare une version publiée et relit le run créé", async () => {
  let submittedRun: string | undefined;
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_create_run": {
        if (!("command_id" in input)) throw new Error("Commande de création attendue.");
        const { command_id, aggregate_id, ...request } = input;
        expect(command_id).toMatch(/^[0-9a-f-]{36}$/u);
        expect(aggregate_id).toMatch(/^[0-9a-f-]{36}$/u);
        expect(command_id).not.toBe(aggregate_id);
        expect(request).toEqual({
          project_id: projectId,
          expected_revision: 0,
          payload: {
            mission_id: run.mission_id,
            source: {
              kind: "workflow_version",
              id: "workflow.feature",
              version: 1,
              digest: definition,
            },
            purpose: "operational",
            selection_reason: "Revue Atlas",
            scope_ref: scope,
          },
        });
        submittedRun = aggregate_id;
        return Promise.resolve({
          receipt_id: "00000000-0000-4000-8000-000000000030",
          command_id,
          aggregate_id,
          accepted_at: "2026-11-23T12:00:00Z",
          new_revision: 1,
          operation_id: null,
          state: "completed",
          event_cursor: {
            stream_id: "00000000-0000-4000-8000-000000000002",
            sequence: 13,
          },
          result_ref: `workflow-run:${aggregate_id}`,
        } satisfies CommandReceipt);
      }
      case "op_get_run":
        expect(submittedRun).toBeDefined();
        expect(input).toEqual({
          project_id: projectId,
          payload: { run_id: submittedRun },
        });
        return Promise.resolve(response({ ...prepared, run_id: submittedRun }));
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  await chooseProject(user, "Atlas");
  await fillRunPreparation(user);
  await user.click(screen.getByRole("button", { name: "Préparer le run" }));

  const observed = within(await screen.findByRole("region", { name: "Run créé" }));
  expect(screen.getByRole("group", { name: "Suivi de la préparation" })).toHaveFocus();
  await user.tab();
  expect(screen.getByRole("button", { name: "Consulter le run créé" })).toHaveFocus();
  await user.click(observed.getByText("Informations techniques de la préparation"));
  expect(observed.getByText(submittedRun ?? "Identifiant absent")).toBeVisible();
  expect(observed.getByText("workflow.feature@1")).toBeVisible();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_create_run",
    "op_get_run",
  ]);
});

it("T-F005-009 (renderer) — isole une préparation incertaine et relit le même run", async () => {
  const otherProject = "00000000-0000-4000-8000-000000000020";
  let requestedId: string | undefined;
  let committed = false;
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(
          response([
            { project_id: projectId, name: "Atlas" },
            { project_id: otherProject, name: "Nova" },
          ]),
        );
      case "op_create_run":
        if (!("command_id" in input)) throw new Error("Commande de création attendue.");
        requestedId = input.aggregate_id;
        return Promise.reject(
          Object.assign(new Error("Reçu perdu"), {
            code: "OutcomeUnknown",
            retry_class: "after_reconciliation",
          }),
        );
      case "op_get_run":
        expect(input).toEqual({
          project_id: projectId,
          payload: { run_id: requestedId },
        });
        return Promise.resolve(
          response({
            ...prepared,
            run_id: requestedId,
            definition_hash: committed ? definition : bundle,
          }),
        );
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  await chooseProject(user, "Atlas");
  await fillRunPreparation(user);
  await user.click(screen.getByRole("button", { name: "Préparer le run" }));

  const preparation = within(screen.getByRole("group", { name: "Suivi de la préparation" }));
  const unknown = await preparation.findByRole("alert");
  expect(unknown).toHaveTextContent("Préparation non confirmée.");
  await user.click(screen.getByText("Référence de l’exécution"));
  expect(screen.getByText(requestedId ?? "Identifiant absent")).toBeVisible();
  expect(screen.queryByRole("region", { name: "Run créé" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Préparer le run" })).not.toBeInTheDocument();

  await chooseProject(user, "Nova");
  expect(
    screen.queryByText("Préparation non confirmée.", { exact: false }),
  ).not.toBeInTheDocument();
  await user.click(await screen.findByRole("button", { name: "Mode avancé" }));
  expect(screen.getByRole("textbox", { name: "Identifiant du workflow" })).toHaveValue("");
  await chooseProject(user, "Atlas");
  const reread = await screen.findByRole("button", { name: "Relire le run demandé" });
  committed = true;
  await user.click(reread);

  const observed = within(await screen.findByRole("region", { name: "Run créé" }));
  await user.click(observed.getByText("Informations techniques de la préparation"));
  expect(observed.getByText(requestedId ?? "Identifiant absent")).toBeVisible();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_create_run",
    "op_get_run",
    "op_get_run",
    "op_get_run",
  ]);
});

it("T-F005-008 (renderer) — transmet le prédécesseur et rend le refus explicite", async () => {
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_create_run":
        expect(input.payload).toMatchObject({ predecessor_run_id: runId });
        return Promise.reject(
          Object.assign(new Error("Le prédécesseur est en cours."), {
            code: "ResourceBusy",
            reason_code: "PREDECESSOR_NOT_TERMINAL",
            retry_class: "after_refresh",
          }),
        );
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  await chooseProject(user, "Atlas");
  await fillRunPreparation(user);
  const predecessor = screen.getByRole("textbox", { name: "Run prédécesseur (facultatif)" });
  await user.type(predecessor, runId);
  await user.click(screen.getByRole("button", { name: "Préparer le run" }));

  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Le run prédécesseur doit être terminé.",
  );
  expect(predecessor).toHaveValue(runId);
  expect(screen.getByRole("button", { name: "Préparer le run" })).toBeEnabled();
  expect(screen.queryByRole("region", { name: "Run créé" })).not.toBeInTheDocument();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_create_run",
  ]);
});

it("T-F005-001 (renderer) — lit la version engagée et l’état du run demandé", async () => {
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    if (command === "op_list_projects") {
      return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
    }
    if (command === "op_get_run") {
      expect(input).toEqual({ project_id: projectId, payload: { run_id: runId } });
      return Promise.resolve(response(run));
    }
    throw new Error(`Opération inattendue : ${command}`);
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  expect(invoke.mock.calls.some(([command]) => command === "op_get_run")).toBe(false);
  await chooseProject(user, "Atlas");
  await user.click(await screen.findByText("Ouvrir par identifiant", { exact: true }));
  await user.type(screen.getByRole("textbox", { name: "Identifiant du run" }), runId);
  await user.keyboard("{Enter}");

  const detail = await openTechnicalRunDetails(user);
  expect(detail.getByText(runId)).toBeVisible();
  expect(detail.getByText("Préparé")).toBeVisible();
  expect(detail.getAllByText("workflow.feature@1")[0]).toBeVisible();
  expect(detail.getByText(definition)).toBeVisible();
  expect(detail.getByText(bundle)).toBeVisible();
  expect(detail.queryByRole("button", { name: "Démarrer le run" })).not.toBeInTheDocument();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_get_run",
  ]);
});

it("T-F005-001 (renderer) — ignore la réponse tardive après le changement de projet", async () => {
  const otherProject = "00000000-0000-4000-8000-000000000020";
  const otherRun = "00000000-0000-4000-8000-000000000021";
  let resolveFirst: ((result: QueryResponse) => void) | undefined;
  const delayed = new Promise<QueryResponse>((resolve) => {
    resolveFirst = resolve;
  });
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    if (command === "op_list_projects") {
      return Promise.resolve(
        response([
          { project_id: projectId, name: "Atlas" },
          { project_id: otherProject, name: "Nova" },
        ]),
      );
    }
    if (command !== "op_get_run") {
      throw new Error(`Opération inattendue : ${command}`);
    }
    return input.project_id === projectId
      ? delayed
      : Promise.resolve(
          response({
            ...run,
            project_id: otherProject,
            run_id: otherRun,
            state: "running",
            revision: 3,
            workflow_version_id: "workflow.feature@2",
          }),
        );
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  await chooseProject(user, "Atlas");
  await user.click(await screen.findByText("Ouvrir par identifiant", { exact: true }));
  await user.type(screen.getByRole("textbox", { name: "Identifiant du run" }), runId);
  await user.keyboard("{Enter}");
  expect(await screen.findByText("Lecture du run…")).toBeVisible();

  await chooseProject(user, "Nova");
  await user.click(await screen.findByText("Ouvrir par identifiant", { exact: true }));
  const runInput = screen.getByRole("textbox", { name: "Identifiant du run" });
  expect(runInput).toHaveValue("");
  await user.type(runInput, otherRun);
  await user.keyboard("{Enter}");
  const detail = await openTechnicalRunDetails(user);
  expect(detail.getByText("workflow.feature@2")).toBeVisible();

  await act(async () => {
    if (resolveFirst === undefined) throw new Error("Réponse différée indisponible");
    resolveFirst(response(run));
    await delayed;
  });
  expect(detail.getByText(otherRun)).toBeVisible();
  expect(detail.getByTestId("workflow-run-state")).toHaveTextContent("En cours");
  expect(detail.queryByText("workflow.feature@1")).not.toBeInTheDocument();
  expect(invoke.mock.calls.filter(([command]) => command === "op_get_run")).toEqual([
    ["op_get_run", { input: { project_id: projectId, payload: { run_id: runId } } }],
    ["op_get_run", { input: { project_id: otherProject, payload: { run_id: otherRun } } }],
  ]);
});

it("T-F005-001 (renderer) — ouvre un run depuis la liste paginée de son projet", async () => {
  const selected = {
    ...run,
    run_id: "00000000-0000-4000-8000-000000000011",
    workflow_version_id: "workflow.feature@2",
    state: "running",
    revision: 3,
  };
  const cursor = "fixture-next-page";
  const listReads: GuiQueryInput[] = [];
  const detailReads: GuiQueryInput[] = [];
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_list_runs":
        listReads.push(input);
        return Promise.resolve(
          input.payload.opaque_cursor === cursor
            ? runListPage(projectId, [selected], null)
            : runListPage(projectId, [run], cursor),
        );
      case "op_get_run":
        detailReads.push(input);
        return Promise.resolve(response(selected));
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  const listing = await browseRuns(user);
  expect(await listing.findByText("Workflow feature@1")).toBeVisible();
  expect(listing.getByText("Préparé")).toBeVisible();
  expect(detailReads).toHaveLength(0);

  await user.click(listing.getByRole("button", { name: "Page suivante" }));
  expect(await listing.findByText("Workflow feature@2")).toBeVisible();
  expect(listing.queryByText("Workflow feature@1")).not.toBeInTheDocument();
  expect(listing.getByRole("button", { name: "Page suivante" })).toBeDisabled();
  await user.click(listing.getByRole("button", { name: `Ouvrir le run ${selected.run_id}` }));

  const detail = await openTechnicalRunDetails(user);
  expect(detail.getByText(selected.run_id)).toBeVisible();
  expect(detail.getByTestId("workflow-run-state")).toHaveTextContent("En cours");
  expect(detail.getByText("workflow.feature@2")).toBeVisible();
  expect(listReads).toEqual([
    { project_id: projectId, payload: { page_size: 20 } },
    { project_id: projectId, payload: { page_size: 20, opaque_cursor: cursor } },
  ]);
  expect(detailReads).toEqual([{ project_id: projectId, payload: { run_id: selected.run_id } }]);
});

it("T-F005-001 (renderer) — reprend depuis la première page après expiration du curseur", async () => {
  const cursor = "fixture-expired-page";
  const reads: GuiQueryInput[] = [];
  const failure: GuiErrorPayload = {
    code: "ResyncRequired",
    reason_code: "CURSOR_EXPIRED",
    retry_class: "after_refresh",
    message: "Le curseur n’est plus servi.",
  };
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_projects") {
      return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
    }
    if (command !== "op_list_runs") throw new Error(`Opération inattendue : ${command}`);
    reads.push(input);
    if (input.payload.opaque_cursor === cursor) {
      return Promise.reject(Object.assign(new Error(failure.message), failure));
    }
    return Promise.resolve(runListPage(projectId, [run], cursor));
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  const listing = await browseRuns(user);
  expect(await listing.findByText("Workflow feature@1")).toBeVisible();
  await user.click(listing.getByRole("button", { name: "Page suivante" }));

  expect(await listing.findByRole("alert")).toHaveTextContent("relue depuis le début");
  expect(listing.queryByRole("button", { name: "Relire la page" })).not.toBeInTheDocument();
  expect(reads).toHaveLength(2);
  await user.click(listing.getByRole("button", { name: "Première page" }));
  expect(await listing.findByText("Workflow feature@1")).toBeVisible();
  expect(reads).toEqual([
    { project_id: projectId, payload: { page_size: 20 } },
    { project_id: projectId, payload: { page_size: 20, opaque_cursor: cursor } },
    { project_id: projectId, payload: { page_size: 20 } },
  ]);
});

it("T-F005-001 (renderer) — repart sans curseur lors du changement de projet", async () => {
  const otherProject = "00000000-0000-4000-8000-000000000020";
  const cursor = "fixture-atlas-next";
  const reads: GuiQueryInput[] = [];
  let finishAtlas: ((value: QueryResponse) => void) | undefined;
  const pendingAtlas = new Promise<QueryResponse>((resolve) => {
    finishAtlas = resolve;
  });
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_projects") {
      return Promise.resolve(
        response([
          { project_id: projectId, name: "Atlas" },
          { project_id: otherProject, name: "Nova" },
        ]),
      );
    }
    if (command !== "op_list_runs") throw new Error(`Opération inattendue : ${command}`);
    reads.push(input);
    if (input.project_id === otherProject) {
      return Promise.resolve(runListPage(otherProject, [], null));
    }
    return input.payload.opaque_cursor === cursor
      ? pendingAtlas
      : Promise.resolve(runListPage(projectId, [run], cursor));
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  const atlas = await browseRuns(user);
  expect(await atlas.findByText("Workflow feature@1")).toBeVisible();
  await user.click(atlas.getByRole("button", { name: "Page suivante" }));
  expect(await atlas.findByRole("status")).toHaveTextContent("Lecture des runs");
  await chooseProject(user, "Nova");
  const nova = within(await screen.findByRole("region", { name: "Runs du projet" }));
  expect(await nova.findByText("Aucune exécution sur cette page.")).toBeVisible();

  await act(async () => {
    if (finishAtlas === undefined) throw new Error("Réponse Atlas différée indisponible");
    finishAtlas(runListPage(projectId, [run], null));
    await pendingAtlas;
  });
  expect(nova.getByText("Aucune exécution sur cette page.")).toBeVisible();
  expect(nova.queryByText("Workflow feature@1")).not.toBeInTheDocument();
  expect(reads).toEqual([
    { project_id: projectId, payload: { page_size: 20 } },
    { project_id: projectId, payload: { page_size: 20, opaque_cursor: cursor } },
    { project_id: otherProject, payload: { page_size: 20 } },
  ]);
});

it("T-F005-004 (renderer) — démarre le run exact et relit son état engagé", async () => {
  let started = false;
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        expect(input).toEqual({ project_id: projectId, payload: { run_id: runId } });
        return Promise.resolve(
          response(started ? { ...prepared, state: "running", revision: 2 } : prepared),
        );
      case "op_start_run": {
        if (!("command_id" in input)) throw new Error("Commande de démarrage attendue.");
        const { command_id, ...target } = input;
        expect(command_id).toMatch(
          /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
        );
        expect(target).toEqual({
          project_id: projectId,
          aggregate_id: runId,
          expected_revision: 1,
          payload: {},
        });
        started = true;
        return Promise.resolve({
          receipt_id: "00000000-0000-4000-8000-000000000030",
          command_id: input.command_id,
          accepted_at: "2026-11-23T12:00:00Z",
          aggregate_id: runId,
          new_revision: 2,
          operation_id: null,
          state: "completed",
          event_cursor: {
            stream_id: "00000000-0000-4000-8000-000000000002",
            sequence: 13,
          },
          result_ref: `workflow-run:${runId}`,
        } satisfies CommandReceipt);
      }
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await screen.findByText("Préparé");
  expect(invoke.mock.calls.some(([command]) => command === "op_start_run")).toBe(false);

  await user.tab();
  await user.tab();
  await user.tab();
  expect(screen.getByText("Plan engagé relu")).toHaveFocus();
  await user.click(screen.getByText("Plan engagé relu"));
  expect(screen.getByTestId("run-committed-plan")).toBeVisible();
  await user.tab();
  await user.tab();
  await user.tab();
  expect(screen.getByRole("button", { name: "Démarrer le run" })).toHaveFocus();
  await user.keyboard("{Enter}");

  const detail = await openTechnicalRunDetails(user);
  await waitFor(() => {
    expect(detail.getByTestId("workflow-run-state")).toHaveTextContent("En cours");
  });
  expect(detail.getAllByText("workflow.feature@1")[0]).toBeVisible();
  expect(detail.queryByRole("button", { name: "Démarrer le run" })).not.toBeInTheDocument();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_get_run",
    "op_start_run",
    "op_get_run",
  ]);
});

it("T-F005-009 (renderer) — relit un démarrage incertain sans renvoyer de commande", async () => {
  let committed = false;
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        expect(input).toEqual({ project_id: projectId, payload: { run_id: runId } });
        return Promise.resolve(
          response(committed ? { ...prepared, state: "running", revision: 2 } : prepared),
        );
      case "op_start_run":
        return Promise.reject(
          Object.assign(new Error("Reçu perdu"), {
            code: "OutcomeUnknown",
            retry_class: "after_reconciliation",
          }),
        );
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await user.click(await screen.findByRole("button", { name: "Démarrer le run" }));

  expect(await screen.findByText("Démarrage non confirmé.")).toBeVisible();
  expect(screen.queryByText("En cours")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Démarrer le run" })).not.toBeInTheDocument();
  committed = true;
  await user.click(screen.getByRole("button", { name: "Relire le résultat du démarrage" }));

  await waitFor(() => {
    expect(screen.getByTestId("workflow-run-state")).toHaveTextContent("En cours");
  });
  expect(screen.queryByText("Démarrage non confirmé.")).not.toBeInTheDocument();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_get_run",
    "op_start_run",
    "op_get_run",
    "op_get_run",
  ]);
});

it("T-F005-001 (renderer) — relit la révision après un conflit de démarrage", async () => {
  let revision = 1;
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        expect(input).toEqual({ project_id: projectId, payload: { run_id: runId } });
        return Promise.resolve(response({ ...prepared, revision }));
      case "op_start_run":
        revision = 2;
        return Promise.reject(
          Object.assign(new Error("Révision périmée"), {
            code: "RevisionConflict",
            retry_class: "after_refresh",
          }),
        );
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await user.click(await screen.findByRole("button", { name: "Démarrer le run" }));

  const detail = await openTechnicalRunDetails(user);
  expect(await detail.findByText("2")).toBeVisible();
  expect(detail.getByText("Préparé")).toBeVisible();
  expect(detail.getByRole("alert")).toHaveTextContent("Les données du run ont changé.");
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_get_run",
    "op_start_run",
    "op_get_run",
  ]);
});

it("T-F005-009 (renderer) — conserve l’identité d’une reprise autorisée et affiche le refus", async () => {
  const starts: GuiCommandInput[] = [];
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        return Promise.resolve(response(prepared));
      case "op_start_run":
        if (!("command_id" in input)) throw new Error("Commande de démarrage attendue.");
        starts.push(input);
        return Promise.reject(
          Object.assign(
            new Error("Démarrage indisponible."),
            starts.length === 1
              ? { code: "ResourceBusy", retry_class: "after_backoff" }
              : { code: "CapabilityDenied", retry_class: "never" },
          ),
        );
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await user.click(await screen.findByRole("button", { name: "Démarrer le run" }));
  const retry = await screen.findByRole("button", { name: "Reprendre le démarrage" });
  expect(starts).toHaveLength(1);
  await user.click(retry);

  expect(await screen.findByRole("alert")).toHaveTextContent("Démarrage refusé.");
  expect(screen.getByText("Préparé")).toBeVisible();
  expect(screen.queryByText("En cours")).not.toBeInTheDocument();
  expect(starts).toHaveLength(2);
  expect(starts[1]).toEqual(starts[0]);
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_get_run",
    "op_start_run",
    "op_start_run",
  ]);
});

it("T-F005-004 (renderer) — affiche le budget épuisé comme un refus de démarrage", async () => {
  const failure: GuiErrorPayload = {
    code: "BudgetExceeded",
    reason_code: "BUDGET_EXHAUSTED",
    retry_class: "after_human_decision",
    message: "Budget réservé au run insuffisant pour l’activation initiale.",
  };
  const invoke = vi.fn((command: string) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs") return Promise.resolve(runListPage(projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        return Promise.resolve(response(prepared));
      case "op_start_run":
        return Promise.reject(Object.assign(new Error(failure.message), failure));
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await user.click(await screen.findByRole("button", { name: "Démarrer le run" }));

  expect(await screen.findByRole("alert")).toHaveTextContent("Budget d’activation épuisé.");
  expect(screen.getByText("Préparé")).toBeVisible();
  expect(screen.queryByText("Démarrage non confirmé.")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Démarrer le run" })).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Actualiser le run" }));
  expect(await screen.findByText("Préparé")).toBeVisible();
  expect(invokedWorkflowCommands(invoke.mock.calls)).toEqual([
    "op_get_daemon_status",
    "op_list_projects",
    "op_get_run",
    "op_start_run",
    "op_get_run",
  ]);
});

it("T-F005-001 (renderer) — actualise la liste ouverte après confirmation de création et de démarrage", async () => {
  const atSequence = (result: QueryResponse, sequence: number): QueryResponse => ({
    ...result,
    watermark: { stream_id: "00000000-0000-4000-8000-000000000002", sequence },
  });
  let submittedRun: string | undefined;
  let phase: "empty" | "prepared" | "running" = "empty";
  let getReads = 0;
  let startRequested = false;
  let startReads = 0;
  const listPhases: string[] = [];
  let finishCreation: ((result: QueryResponse) => void) | undefined;
  let finishStart: ((result: QueryResponse) => void) | undefined;
  const creationRead = new Promise<QueryResponse>((resolve) => {
    finishCreation = resolve;
  });
  const startRead = new Promise<QueryResponse>((resolve) => {
    finishStart = resolve;
  });
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_list_runs": {
        expect(input).toEqual({ project_id: projectId, payload: { page_size: 20 } });
        listPhases.push(phase);
        const rows =
          phase === "empty"
            ? []
            : [
                {
                  ...run,
                  run_id: submittedRun ?? "",
                  state: phase,
                  revision: phase === "running" ? 2 : 1,
                },
              ];
        const sequence = phase === "empty" ? 12 : phase === "prepared" ? 13 : 14;
        return Promise.resolve(atSequence(runListPage(projectId, rows, null), sequence));
      }
      case "op_create_run": {
        if (!("command_id" in input)) throw new Error("Commande de création attendue.");
        expect(input.project_id).toBe(projectId);
        expect(input.expected_revision).toBe(0);
        expect(input.aggregate_id).toMatch(/^[0-9a-f-]{36}$/u);
        expect(input.payload).toEqual({
          mission_id: run.mission_id,
          source: {
            kind: "workflow_version",
            id: "workflow.feature",
            version: 1,
            digest: definition,
          },
          purpose: "operational",
          selection_reason: "Revue Atlas",
          scope_ref: scope,
        });
        submittedRun = input.aggregate_id;
        return Promise.resolve({
          receipt_id: "00000000-0000-4000-8000-000000000030",
          command_id: input.command_id,
          aggregate_id: input.aggregate_id,
          accepted_at: "2026-11-23T12:00:00Z",
          new_revision: 1,
          operation_id: null,
          state: "completed",
          event_cursor: {
            stream_id: "00000000-0000-4000-8000-000000000002",
            sequence: 13,
          },
          result_ref: `workflow-run:${input.aggregate_id}`,
        } satisfies CommandReceipt);
      }
      case "op_get_run":
        expect(input).toEqual({
          project_id: projectId,
          payload: { run_id: submittedRun },
        });
        getReads += 1;
        if (getReads === 1) return creationRead;
        if (startRequested) {
          startReads += 1;
          if (startReads === 1) return startRead;
          phase = "running";
          const running = {
            ...prepared,
            run_id: submittedRun,
            state: "running",
            revision: 3,
          };
          return Promise.resolve(atSequence(response(running), 15));
        }
        return Promise.resolve(atSequence(response({ ...prepared, run_id: submittedRun }), 13));
      case "op_start_run": {
        if (!("command_id" in input)) throw new Error("Commande de démarrage attendue.");
        expect(input.project_id).toBe(projectId);
        expect(input.aggregate_id).toBe(submittedRun);
        expect(input.expected_revision).toBe(1);
        expect(input.payload).toEqual({});
        startRequested = true;
        return Promise.resolve({
          receipt_id: "00000000-0000-4000-8000-000000000031",
          command_id: input.command_id,
          aggregate_id: input.aggregate_id,
          accepted_at: "2026-11-23T12:00:01Z",
          new_revision: 2,
          operation_id: null,
          state: "completed",
          event_cursor: {
            stream_id: "00000000-0000-4000-8000-000000000002",
            sequence: 14,
          },
          result_ref: `workflow-run:${input.aggregate_id}`,
        } satisfies CommandReceipt);
      }
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  const listing = await browseRuns(user);
  expect(await listing.findByText("Aucune exécution sur cette page.")).toBeVisible();
  await fillRunPreparation(user);
  await user.click(screen.getByRole("button", { name: "Préparer le run" }));
  await waitFor(() => {
    expect(getReads).toBe(1);
  });
  expect(listPhases).toEqual(["empty"]);
  const createdRun = submittedRun;
  const resolveCreation = finishCreation;
  if (createdRun === undefined || resolveCreation === undefined) {
    throw new Error("Lecture de confirmation de création indisponible.");
  }
  await act(async () => {
    phase = "prepared";
    resolveCreation(atSequence(response({ ...prepared, run_id: createdRun }), 13));
    await creationRead;
  });
  const created = within(await screen.findByRole("region", { name: "Run créé" }));
  await user.click(created.getByText("Informations techniques de la préparation"));
  expect(created.getByText(createdRun)).toBeVisible();
  const currentList = () => within(screen.getByRole("region", { name: "Runs du projet" }));
  await waitFor(() => {
    expect(
      currentList().getByRole("button", { name: `Ouvrir le run ${createdRun}` }),
    ).toBeVisible();
  });
  expect(currentList().getByText("Préparé")).toBeVisible();
  expect(listPhases).toContain("prepared");

  await user.click(created.getByRole("button", { name: "Consulter le run créé" }));
  const detail = within(await screen.findByRole("region", { name: "Détail du run" }));
  const startButton = await detail.findByRole("button", { name: "Démarrer le run" });
  const beforeStartReadCount = listPhases.length;
  await user.click(startButton);
  await waitFor(() => {
    expect(startReads).toBe(1);
  });
  expect(listPhases).toHaveLength(beforeStartReadCount);
  const resolveStart = finishStart;
  if (resolveStart === undefined) {
    throw new Error("Lecture de confirmation de démarrage indisponible.");
  }
  await act(async () => {
    resolveStart(atSequence(response({ ...prepared, run_id: createdRun, revision: 2 }), 14));
    await startRead;
  });
  expect(listPhases).toHaveLength(beforeStartReadCount);
  expect(detail.getByText("Préparé")).toBeVisible();
  await user.click(detail.getByRole("button", { name: "Relire le résultat du démarrage" }));
  await waitFor(() => {
    expect(detail.getByTestId("workflow-run-state")).toHaveTextContent("En cours");
  });
  await waitFor(() => {
    expect(currentList().getByText("En cours")).toBeVisible();
  });
  expect(currentList().getByRole("button", { name: `Ouvrir le run ${createdRun}` })).toBeVisible();
  expect(listPhases.slice(beforeStartReadCount)).toContain("running");
  expect(invoke.mock.calls.filter(([command]) => command === "op_create_run")).toHaveLength(1);
  expect(invoke.mock.calls.filter(([command]) => command === "op_start_run")).toHaveLength(1);
});

it("ouvre le run ciblé par le tableau de bord et conserve une seule surface graphique", async () => {
  const transport = new FixtureTransport({
    queries: {
      ListRuns: runListPage(projectId, [run], null),
      GetRun: response(prepared),
      ListWorkflows: response({ items: [] }),
      GetWorkflowVersion: response({}),
      ListMissions: response({ items: [] }),
    },
  });
  render(
    <ProjectContext.Provider value={{ projectId, setProjectId: () => undefined, workspace: null }}>
      <NavigationTargetContext.Provider value={{ kind: "run", id: runId, projectId, nonce: 1 }}>
        <WorkflowRunPanel transport={transport} />
      </NavigationTargetContext.Provider>
    </ProjectContext.Provider>,
  );
  expect(await screen.findByTestId("workflow-run-state")).toHaveTextContent("Préparé");
  expect(
    screen.getAllByRole("group", { name: "Surface du graphe, défilement horizontal et vertical" }),
  ).toHaveLength(1);
  expect(transport.queries("GetRun")[0]?.request.payload).toEqual({ run_id: runId });
});

it("filtre les runs non terminés de la page après le clic KPI", async () => {
  const transport = new FixtureTransport({
    queries: {
      ListRuns: runListPage(
        projectId,
        [run, { ...run, run_id: "00000000-0000-4000-8000-000000000011", state: "succeeded" }],
        null,
      ),
      ListWorkflows: response({ items: [] }),
      ListMissions: response({ items: [] }),
    },
  });
  render(
    <ProjectContext.Provider value={{ projectId, setProjectId: () => undefined, workspace: null }}>
      <NavigationTargetContext.Provider
        value={{ kind: "run", filter: "active", projectId, nonce: 2 }}
      >
        <WorkflowRunPanel transport={transport} />
      </NavigationTargetContext.Provider>
    </ProjectContext.Provider>,
  );
  expect(await screen.findByRole("button", { name: "Ouvrir le run " + runId })).toBeVisible();
  expect(
    screen.queryByRole("button", { name: "Ouvrir le run 00000000-0000-4000-8000-000000000011" }),
  ).not.toBeInTheDocument();
  expect(screen.getByText("Exécutions non terminées de cette page.")).toBeVisible();
});

it("actualise les étapes lorsqu’un événement d’action appartient au run, même avec un autre agrégat", async () => {
  const transport = new FixtureTransport({
    stream: { cursor: { stream_id: projectId, sequence: 12 } },
    queries: {
      ListRuns: runListPage(projectId, [run], null),
      GetRun: response({ ...prepared, state: "running" }),
      ListWorkflows: response({ items: [] }),
      GetWorkflowVersion: response({}),
      ListMissions: response({ items: [] }),
    },
  });
  render(
    <ProjectContext.Provider value={{ projectId, setProjectId: () => undefined, workspace: null }}>
      <NavigationTargetContext.Provider value={{ kind: "run", id: runId, projectId, nonce: 3 }}>
        <WorkflowRunPanel transport={transport} daemonReady />
      </NavigationTargetContext.Provider>
    </ProjectContext.Provider>,
  );
  await screen.findByTestId("workflow-run-state");
  await waitFor(() => {
    expect(transport.subscriptions()).toHaveLength(1);
  });
  expect(transport.subscriptions()[0]?.request).toMatchObject({ aggregate_id: null });
  const count = transport.queries("GetRun").length;
  act(() => {
    transport.pushNotification({
      kind: "events",
      cursor: { stream_id: projectId, sequence: 14 },
      events: [
        {
          event_id: "00000000-0000-4000-8000-000000000033",
          stream_id: projectId,
          sequence: 14,
          event_type: "ActionOutcomeObserved",
          schema_version: 1,
          occurred_at: "2026-12-05T05:00:00Z",
          recorded_at: "2026-12-05T05:00:00Z",
          project_id: projectId,
          aggregate_id: "00000000-0000-4000-8000-000000000034",
          aggregate_revision: 2,
          actor_ref: "user:local",
          correlation_id: runId,
          causation: { kind: "command", id: runId },
          command_id: runId,
          payload_hash: definition,
          payload: { run_id: runId },
          sensitivity: "project",
        },
      ],
    });
  });
  await waitFor(() => {
    expect(transport.queries("GetRun").length).toBeGreaterThan(count);
  });
});

it("relit les références automation et le plan engagé du run CSV", async () => {
  const automation = {
    automation_version_id: "csv.review@1",
    data_revision_id: "data.revision@4",
    automation_mode: "review",
  };
  const transport = new FixtureTransport({
    queries: { GetRun: response({ ...prepared, automation }), GetWorkflowVersion: response({}) },
  });
  render(<WorkflowRunViewer transport={transport} projectId={projectId} runId={runId} />);
  expect(await screen.findByText("Données engagées du run")).toBeVisible();
  expect(screen.getByText(automation.data_revision_id)).toBeVisible();
  expect(screen.getByText(automation.automation_version_id)).toBeVisible();
  expect(screen.getByText("Revue contrôlée")).toBeVisible();
  await userEvent.setup().click(screen.getByText("Plan engagé relu"));
  expect(screen.getByTestId("run-committed-plan")).toHaveTextContent(definition);
});

it("M58 — masque les empreintes SHA-256 av-/dr- derrière un tiroir technique et traduit automation_mode en français", async () => {
  const opaqueAv = "av-424a40cc8f67457957520c0613f20123f08cb4c995e61e85d7a8aa482ab92f12";
  const opaqueDr = "dr-13a13c670385da399927a8228dd6ee460f0f24ba8e4fcbc889e4f198fe008fd4";
  const transport = new FixtureTransport({
    queries: {
      GetRun: response({
        ...prepared,
        automation: {
          automation_version_id: opaqueAv,
          data_revision_id: opaqueDr,
          automation_mode: "replay",
        },
      }),
      GetWorkflowVersion: response({}),
    },
  });
  render(<WorkflowRunViewer transport={transport} projectId={projectId} runId={runId} />);
  const section = await screen.findByRole("region", { name: "Données engagées du run" });
  expect(within(section).getByText("Rejeu déterministe")).toBeVisible();
  expect(within(section).getByText("Procédure scellée (vérifiée)")).toBeVisible();
  expect(within(section).getByText("Révision validée (scellée)")).toBeVisible();
  const sealDetails = within(section)
    .getByText("Empreintes techniques de scellement")
    .closest("details");
  expect(sealDetails).not.toBeNull();
  expect(sealDetails?.open).toBe(false);
  await userEvent.setup().click(within(section).getByText("Empreintes techniques de scellement"));
  expect(within(section).getByText(opaqueAv)).toBeVisible();
  expect(within(section).getByText(opaqueDr)).toBeVisible();
});

it("distingue la fin du rapprochement CSV de la concordance et montre les résultats observés", async () => {
  const outputs = {
    report_complete: true,
    all_matched: false,
    report_content_hash: definition,
    report_digest: bundle,
    data_revision_id: "csv.data@2",
    mutation_count: 0,
    summary: {
      left_row_count: 12,
      right_row_count: 11,
      matched_count: 9,
      missing_left_count: 1,
      missing_right_count: 2,
      mismatch_count: 1,
      duplicate_count: 0,
      amount_totals: [
        {
          column: "amount",
          left_total_minor: "12000000000000000000000000000000000001",
          right_total_minor: "11999999999999999999999999999999999901",
          delta_minor: "100",
        },
      ],
    },
  };
  const transport = new FixtureTransport({
    queries: {
      GetRun: response({
        ...prepared,
        state: "succeeded",
        replay_actions: [{ action_id: "csv-action", state: "observed_success", outputs }],
      }),
      GetWorkflowVersion: response({}),
    },
  });
  render(<WorkflowRunViewer transport={transport} projectId={projectId} runId={runId} />);
  const result = await screen.findByRole("region", { name: "Résultat du rapprochement CSV" });
  expect(within(result).getByText("Rapport complet")).toBeVisible();
  expect(within(result).getByText("Écarts détectés")).toBeVisible();
  expect(within(result).getByText("12")).toBeVisible();
  expect(within(result).getByText("11")).toBeVisible();
  expect(within(result).getByText("9")).toBeVisible();
  expect(within(result).getByText("100")).toBeVisible();
  expect(within(result).getByText("12000000000000000000000000000000000001")).toBeVisible();
  expect(within(result).getByText("Mutations appliquées").nextElementSibling).toHaveTextContent(
    "0",
  );
  await userEvent.setup().click(within(result).getByText("Références du rapport observé"));
  expect(within(result).getByText("csv.data@2")).toBeVisible();
});

for (const [op, requestLabel] of [
  ["PauseRun", "Demande de pause"],
  ["ResumeRun", "Demande de reprise"],
  ["CancelRun", "Demande d’annulation"],
] as const) {
  it.each(["accepted", "completed", "rejected", "blocked"] as const)(
    `T-F014-012 — ${op} distingue le reçu %s de l’état effectif`,
    async (receiptState) => {
      const transport = new FixtureTransport({
        queries: { GetRun: response({ ...run, state: "running", revision: 5 }) },
        commands: {
          [op]: {
            receipt_id: "00000000-0000-4000-8000-000000000030",
            command_id: "00000000-0000-4000-8000-000000000031",
            aggregate_id: runId,
            accepted_at: "2026-12-05T00:00:00Z",
            new_revision: 6,
            operation_id: null,
            state: receiptState,
            event_cursor: null,
            result_ref: null,
          },
        },
      });
      const feedback: RunControlFeedbackState[] = [];
      const onSuccess = vi.fn();
      await executeRunControlWithRetry(transport, {
        op,
        projectId,
        runId,
        initialRevision: 5,
        reason: "Test",
        setFeedback: (next) => {
          if (typeof next !== "function") feedback.push(next);
        },
        onSuccess,
      });
      expect(feedback[0] && "message" in feedback[0] ? feedback[0].message : null).toBe(
        `${requestLabel} en cours…`,
      );
      const result = feedback.at(-1);
      if (!result || result.kind === "outcome_unknown")
        throw new Error("Retour de commande absent");
      const ending = {
        accepted: "acceptée",
        completed: "traitée",
        rejected: "refusée",
        blocked: "bloquée",
      }[receiptState];
      expect(result.message).toBe(
        `${requestLabel} ${ending}.${receiptState === "accepted" || receiptState === "completed" ? " L’état effectif est affiché dans le détail de l’exécution." : ""}`,
      );
      expect(onSuccess).toHaveBeenCalledTimes(
        receiptState === "accepted" || receiptState === "completed" ? 1 : 0,
      );
      render(<RunControlFeedbackBanner feedback={result} onInspectReceipt={vi.fn()} />);
      const banner = screen.getByTestId("run-control-feedback");
      const details = within(banner).getByText("Détails de la demande").closest("details");
      expect(details).not.toHaveAttribute("open");
      expect(banner.querySelector("p.mono")).toHaveTextContent("révision du reçu=6");
      expect(banner.querySelector("p.mono")).toHaveTextContent(op);
    },
  );
}

it("T-F005-001 M16 — relit un aperçu périmé avant confirmation explicite", async () => {
  const digest = () => "sha256:" + String(revision).repeat(64);
  const attempts: GuiCommandInput[] = [];
  let revision = 1;
  const invoke = vi.fn((command: string, { input }: { input: GuiQueryInput | GuiCommandInput }) => {
    if (command === "op_get_daemon_status") return Promise.resolve(response({ mode: "ready" }));
    if (command === "op_list_runs")
      return Promise.resolve(runListPage(input.project_id ?? projectId, [], null));
    switch (command) {
      case "op_list_projects":
        return Promise.resolve(response([{ project_id: projectId, name: "Atlas" }]));
      case "op_get_run":
        expect(input).toEqual({ project_id: projectId, payload: { run_id: runId } });
        return Promise.resolve(
          response({
            ...prepared,
            revision,
            automation: {
              automation_version_id: "a",
              data_revision_id: "d",
              automation_mode: "replay",
            },
            preview_digest: digest(),
          }),
        );
      case "op_start_run":
        attempts.push(input as GuiCommandInput);
        revision = 2;
        return Promise.reject(
          Object.assign(new Error("Révision périmée"), {
            code: "ContractViolation",
            reason_code: "STALE_EVIDENCE",
            retry_class: "after_refresh",
          }),
        );
      default:
        throw new Error(`Opération inattendue : ${command}`);
    }
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const user = userEvent.setup();
  render(<App agentCount={4} eventTotalCount={12} diffLineCount={20} />);

  await consultRun(user);
  await user.click(await screen.findByRole("button", { name: "Démarrer le run" }));

  const detail = await openTechnicalRunDetails(user);
  expect(await detail.findByText("2")).toBeVisible();
  expect(detail.getByText("Préparé")).toBeVisible();
  expect(detail.getByRole("alert")).toHaveTextContent("L’aperçu préparé du run a changé.");
  expect(attempts).toHaveLength(1);
  expect(attempts[0]?.payload).toEqual({ expected_preview_digest: "sha256:" + "1".repeat(64) });
  await user.click(await screen.findByRole("button", { name: "Démarrer le run" }));
  expect(attempts[1]?.payload).toEqual({ expected_preview_digest: digest() });
  expect(attempts[1]?.command_id).not.toEqual(attempts[0]?.command_id);
});

it("T-F005-001 M16 — un worker terminé ne figure pas comme actif", async () => {
  const transport = new FixtureTransport({
    queries: {
      GetRun: response({ ...prepared, state: "succeeded", replay_workers: [{ state: "ended" }] }),
    },
  });
  render(<WorkflowRunViewer transport={transport} projectId={projectId} runId={runId} />);
  await userEvent.setup().click(await screen.findByText("Informations techniques du run"));
  expect(screen.queryByText("Workers de replay actifs")).not.toBeInTheDocument();
  expect(screen.getByText("Workers de replay observés")).toBeVisible();
});
