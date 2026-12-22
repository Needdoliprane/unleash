// SPDX-License-Identifier: Apache-2.0

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  WorkflowRunFlowChart,
  type LiveWorkflowStepProgress,
} from "../components/charts/WorkflowRunFlowChart";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import { estimateStaticStepActivations } from "../components/workflows/visualWorkflowEditorModel";
import type { WorkflowGraphData } from "../components/workflows/workflowGraphModel";
import { WorkflowRunPanel } from "../components/WorkflowRunPanel";
import type { TransportAdapter } from "../ipc/types";

type EventSubscriber = Parameters<TransportAdapter["subscribeEvents"]>[1];
type EventNotif = Parameters<EventSubscriber>[0];

afterEach(cleanup);

function makeLinearGraph(
  states: readonly [string | undefined, string | undefined, string | undefined],
): WorkflowGraphData {
  return {
    fromDefinition: true,
    nodes: [
      { id: "in", label: "Entrée", kind: "input", column: 0, row: 0, state: "running" },
      {
        id: "step-1",
        label: "Collecter pièces",
        kind: "action",
        column: 1,
        row: 0,
        ...(states[0] ? { state: states[0] } : {}),
      },
      {
        id: "step-2",
        label: "Valider conformité",
        kind: "action",
        column: 2,
        row: 0,
        ...(states[1] ? { state: states[1] } : {}),
      },
      {
        id: "step-3",
        label: "Publier synthèse",
        kind: "action",
        column: 3,
        row: 0,
        ...(states[2] ? { state: states[2] } : {}),
      },
    ],
    edges: [
      { from: "in", to: "step-1", label: "Départ" },
      { from: "step-1", to: "step-2", label: "Puis" },
      { from: "step-2", to: "step-3", label: "Puis" },
    ],
  };
}

describe("Fluidité visuelle d’avancement des étapes de workflow (Mandat 51)", () => {
  it("affiche chaque transition d’étape PENDING -> RUNNING -> AWAITING_APPROVAL -> SUCCEEDED sans téléportation dans WorkflowRunFlowChart", () => {
    const initialSteps: LiveWorkflowStepProgress[] = [
      { id: "step-1", label: "Collecter pièces", state: "running" },
      { id: "step-2", label: "Valider conformité", state: "pending" },
      { id: "step-3", label: "Publier synthèse", state: "pending" },
    ];

    const { rerender } = render(
      <WorkflowRunFlowChart state="running" stepCount={3} liveSteps={initialSteps} />,
    );

    const bar = screen.getByTestId("workflow-run-progress-bar");
    const visiblePercent = () =>
      screen.getByTestId("workflow-run-flow-chart").querySelector(".ui-flow-progress-pct")
        ?.textContent;
    expect(visiblePercent()).toBe("0 %");
    expect(bar.getAttribute("aria-valuenow")).toBe("0");
    expect(screen.getByTestId("workflow-active-step-callout")).toHaveTextContent(
      /Collecter pièces/i,
    );
    const strip = screen.getByTestId("workflow-live-steps-strip");
    expect(
      Array.from(strip.querySelectorAll("[data-step-state]")).map((el) =>
        el.getAttribute("data-step-state"),
      ),
    ).toEqual(["running", "pending", "pending"]);

    rerender(
      <WorkflowRunFlowChart
        state="paused"
        stepCount={3}
        liveSteps={[
          { id: "step-1", label: "Collecter pièces", state: "succeeded" },
          { id: "step-2", label: "Valider conformité", state: "awaiting_approval" },
          { id: "step-3", label: "Publier synthèse", state: "pending" },
        ]}
      />,
    );

    expect(screen.getByTestId("workflow-run-progress-bar").getAttribute("aria-valuenow")).toBe(
      "33",
    );
    expect(visiblePercent(), "R3-14: visible percentage for one step out of three").toBe("33 %");
    expect(screen.getByTestId("workflow-active-step-callout")).toHaveTextContent(
      /Valider conformité/i,
    );
    expect(
      Array.from(
        screen.getByTestId("workflow-live-steps-strip").querySelectorAll("[data-step-state]"),
      ).map((el) => el.getAttribute("data-step-state")),
    ).toEqual(["succeeded", "awaiting_approval", "pending"]);

    rerender(
      <WorkflowRunFlowChart
        state="succeeded"
        stepCount={3}
        liveSteps={[
          { id: "step-1", label: "Collecter pièces", state: "succeeded" },
          { id: "step-2", label: "Valider conformité", state: "succeeded" },
          { id: "step-3", label: "Publier synthèse", state: "succeeded" },
        ]}
      />,
    );

    expect(screen.getByTestId("workflow-run-progress-bar").getAttribute("aria-valuenow")).toBe(
      "100",
    );
    expect(
      Array.from(
        screen.getByTestId("workflow-live-steps-strip").querySelectorAll("[data-step-state]"),
      ).map((el) => el.getAttribute("data-step-state")),
    ).toEqual(["succeeded", "succeeded", "succeeded"]);
    expect(visiblePercent()).toBe("100 %");
  });

  it("allume nœuds actifs + arêtes en flux + suivi doux débrayable (WCAG 2.2.2) dans WorkflowGraph", () => {
    const scrollToSpy = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollTo", {
      configurable: true,
      writable: true,
      value: scrollToSpy,
    });

    const { rerender, container } = render(
      <WorkflowGraph
        title="Graphe live"
        graph={makeLinearGraph(["running", undefined, undefined])}
      />,
    );

    const node1 = container.querySelector('[data-workflow-node="step-1"]');
    expect(node1?.getAttribute("data-active")).toBe("true");
    const edges1 = Array.from(container.querySelectorAll(".workflow-graph-link")).map((el) =>
      el.getAttribute("data-edge-state"),
    );
    expect(edges1).toEqual(["active", "idle", "idle"]);

    const followToggle = screen.getByTestId("workflow-graph-follow-toggle");
    expect(followToggle).toHaveTextContent(/Figer la vue/i);

    scrollToSpy.mockClear();
    rerender(
      <WorkflowGraph
        title="Graphe live"
        graph={makeLinearGraph(["succeeded", "running", undefined])}
      />,
    );

    const edges2 = Array.from(container.querySelectorAll(".workflow-graph-link")).map((el) =>
      el.getAttribute("data-edge-state"),
    );
    expect(edges2).toEqual(["done", "active", "idle"]);
    expect(scrollToSpy).toHaveBeenCalled();

    // Arrêt du suivi automatique (WCAG 2.2.2 Pause, Stop, Hide)
    fireEvent.click(followToggle);
    expect(followToggle).toHaveTextContent(/Suivre l’étape active/i);
    scrollToSpy.mockClear();
    rerender(
      <WorkflowGraph
        title="Graphe live"
        graph={makeLinearGraph(["succeeded", "succeeded", "running"])}
      />,
    );
    expect(scrollToSpy).not.toHaveBeenCalled();
  });

  it("ouvre l’abonnement SSE dès l’état prepared pour ne manquer aucune transition d’étape au démarrage", async () => {
    const projectId = "11111111-1111-4111-8111-111111111111";
    const runId = "22222222-2222-4222-8222-222222222222";
    const versionId = "33333333-3333-4333-8333-333333333333";
    let subscriber: EventSubscriber | null = null;
    let runState = "prepared";

    const subscribeEventsSpy = vi.fn((_req: unknown, cb: EventSubscriber) => {
      subscriber = cb;
      return Promise.resolve({ close: vi.fn() });
    });
    const transport: TransportAdapter = {
      isConnected: () => true,
      executeQuery: vi.fn((op) => {
        if (op === "ListProjects") {
          return Promise.resolve({
            result: {
              items: [{ project_id: projectId, name: "Astérive Systèmes", root_path: "/tmp" }],
              coverage: { status: "complete" },
              next_cursor: null,
            },
          });
        }
        if (op === "ListRuns") {
          return Promise.resolve({
            result: {
              project_id: projectId,
              items: [
                {
                  run_id: runId,
                  workflow_version_id: versionId,
                  state: runState,
                  revision: runState === "prepared" ? 1 : 2,
                },
              ],
              coverage: { status: "complete" },
              next_cursor: null,
            },
          });
        }
        if (op === "ListWorkflows") {
          return Promise.resolve({ result: { items: [] } });
        }
        if (op === "GetRun") {
          return Promise.resolve({
            result: {
              project_id: projectId,
              run_id: runId,
              state: runState,
              purpose: "operational",
              revision: runState === "prepared" ? 1 : 2,
              mission_id: "44444444-4444-4444-8444-444444444444",
              workflow_version_id: versionId,
              definition_hash: "sha256:abc",
              effective_bundle_hash: "sha256:def",
              steps:
                runState === "running"
                  ? [{ step_id: "s1", definition_node_id: "collecte_factures", state: "running" }]
                  : [],
              replay_actions: [],
              replay_workers: [],
              for_each_cursors:
                runState === "running"
                  ? [
                      {
                        step_id: "00000141-c65f-4aad-8000-000000000001",
                        next_index: 10,
                        item_count: 50,
                        phase: "running",
                      },
                    ]
                  : [],
            },
          });
        }
        return Promise.resolve({ result: {} });
      }),
      submitCommand: vi.fn(),
      subscribeEvents: subscribeEventsSpy,
      close: vi.fn(),
    } as unknown as TransportAdapter;

    render(<WorkflowRunPanel transport={transport} daemonReady />);
    const openBtn = await screen.findByRole("button", { name: new RegExp(runId) });
    fireEvent.click(openBtn);

    await waitFor(() => {
      expect(subscribeEventsSpy).toHaveBeenCalled();
    });

    runState = "running";
    const fireSubscriber = subscriber as EventSubscriber | null;
    fireSubscriber?.({
      kind: "events",
      events: [
        {
          event_id: "ev-1",
          seq: 1,
          aggregate_id: runId,
          event_type: "StepStarted",
          payload: { run_id: runId },
        },
      ],
    } as unknown as EventNotif);

    await waitFor(
      () => {
        expect(screen.getByTestId("workflow-active-step-callout")).toHaveTextContent(
          /Collecte factures/i,
        );
        expect(screen.getByTestId("workflow-live-steps-strip")).toHaveTextContent(
          /Traitement par lot/i,
        );
        expect(screen.getByTestId("workflow-live-steps-strip")).not.toHaveTextContent(/00000141/i);
      },
      { timeout: 1000 },
    );
  });

  it("affiche 100 % sur un run succeeded même si un curseur for_each est présent et calcule la borne statique for_each/repeat", () => {
    render(
      <WorkflowRunFlowChart
        state="succeeded"
        stepCount={4}
        liveSteps={[
          { id: "s1", label: "Étape 1", state: "succeeded" },
          { id: "s2", label: "Étape 2", state: "succeeded" },
          { id: "s3", label: "Étape 3", state: "succeeded" },
          { id: "loop", label: "Boucle", state: "pending" },
        ]}
      />,
    );
    expect(screen.getByTestId("workflow-run-progress-bar").getAttribute("aria-valuenow")).toBe(
      "100",
    );

    const bound = estimateStaticStepActivations({
      id: "seq",
      kind: "sequence",
      steps: [
        { id: "a1", kind: "action" },
        { id: "loop", kind: "for_each", max_items: 100, body: { id: "item", kind: "fail" } },
      ],
    });
    expect(bound).toBeGreaterThanOrEqual(103);
  });

  it("maintient le bouton Mettre en pause actif et envoie PauseRun pendant un rafraîchissement SSE GetRun en vol", async () => {
    const projectId = "11111111-1111-4111-8111-111111111111";
    const runId = "22222222-2222-4222-8222-222222222222";
    const versionId = "33333333-3333-4333-8333-333333333333";
    let subscriber: EventSubscriber | null = null;
    let getRunCount = 0;
    let releasePendingGetRun: (() => void) | null = null;

    const makeRunningRun = (rev: number) => ({
      project_id: projectId,
      run_id: runId,
      state: "running",
      purpose: "operational",
      revision: rev,
      mission_id: "44444444-4444-4444-8444-444444444444",
      workflow_version_id: versionId,
      definition_hash: "sha256:abc",
      effective_bundle_hash: "sha256:def",
      steps: [{ step_id: "s1", definition_node_id: "collecte_factures", state: "running" }],
      replay_actions: [],
      replay_workers: [],
      for_each_cursors: [],
    });

    const submitCommandSpy = vi.fn(
      (op: string, req: { command_id: string; aggregate_id: string }) =>
        Promise.resolve({
          command_id: req.command_id,
          aggregate_id: req.aggregate_id,
          new_revision: 3,
          state: "completed",
          operation_id: null,
          result_ref: `${op}:${req.aggregate_id}`,
        }),
    );

    const transport: TransportAdapter = {
      isConnected: () => true,
      executeQuery: vi.fn((op) => {
        if (op === "ListProjects") {
          return Promise.resolve({
            result: {
              items: [{ project_id: projectId, name: "Astérive Systèmes", root_path: "/tmp" }],
              coverage: { status: "complete" },
              next_cursor: null,
            },
          });
        }
        if (op === "ListRuns") {
          return Promise.resolve({
            result: {
              project_id: projectId,
              items: [
                { run_id: runId, workflow_version_id: versionId, state: "running", revision: 2 },
              ],
              coverage: { status: "complete" },
              next_cursor: null,
            },
          });
        }
        if (op === "ListWorkflows") {
          return Promise.resolve({ result: { items: [] } });
        }
        if (op === "GetRun") {
          getRunCount += 1;
          if (getRunCount === 1) {
            return Promise.resolve({ result: makeRunningRun(2) });
          }
          if (getRunCount === 2) {
            // Simule un rafraîchissement SSE GetRun lent en vol (read.state === "loading").
            return new Promise((resolve) => {
              releasePendingGetRun = () => {
                resolve({ result: makeRunningRun(3) });
              };
            });
          }
          // Relecture fraîche effectuée par executeRunControlWithRetry avant PauseRun.
          return Promise.resolve({ result: makeRunningRun(3) });
        }
        return Promise.resolve({ result: {} });
      }),
      submitCommand: submitCommandSpy,
      subscribeEvents: vi.fn((_req: unknown, cb: EventSubscriber) => {
        subscriber = cb;
        return Promise.resolve({ close: vi.fn() });
      }),
      close: vi.fn(),
    } as unknown as TransportAdapter;

    render(<WorkflowRunPanel transport={transport} daemonReady />);
    fireEvent.click(await screen.findByRole("button", { name: new RegExp(runId) }));

    const pauseBtn = await screen.findByRole("button", { name: "Mettre en pause" });
    await waitFor(() => {
      expect(pauseBtn).toBeEnabled();
    });

    // Déclenche un rafraîchissement SSE qui laisse GetRun en cours (loading).
    const fireSub = subscriber as EventSubscriber | null;
    fireSub?.({
      kind: "events",
      events: [
        {
          event_id: "ev-2",
          seq: 2,
          aggregate_id: runId,
          event_type: "StepProgress",
          payload: { run_id: runId },
        },
      ],
    } as unknown as EventNotif);

    await waitFor(() => {
      expect(getRunCount).toBeGreaterThanOrEqual(2);
    });

    // Le bouton reste actif sans clignoter et transmet immédiatement PauseRun.
    expect(pauseBtn).toBeEnabled();
    await userEvent.setup().click(pauseBtn);
    await waitFor(() => {
      expect(submitCommandSpy).toHaveBeenCalledWith(
        "PauseRun",
        expect.objectContaining({ aggregate_id: runId, expected_revision: 3 }),
      );
    });

    const release = releasePendingGetRun as (() => void) | null;
    release?.();
  });

  it("aligne la barre Réussis sur sa propre ligne sans décalage d'animation sur Échoués (UX-M58-07)", () => {
    const { container, rerender } = render(
      <WorkflowRunFlowChart
        state="running"
        stepCount={3}
        batchCompleted={0}
        batchFailed={0}
        batchTotal={450}
      />,
    );
    rerender(
      <WorkflowRunFlowChart
        state="running"
        stepCount={3}
        batchCompleted={213}
        batchFailed={0}
        batchTotal={450}
      />,
    );
    const rects = Array.from(container.querySelectorAll(".recharts-bar-rectangle path"));
    const byFill = (token: string) => rects.find((el) => el.getAttribute("fill") === token);
    const successBar = byFill("var(--color-success)");
    const failedBar = byFill("var(--color-danger)");
    const remainingBar = byFill("var(--color-text-secondary)");
    expect(successBar).toBeTruthy();
    expect(remainingBar).toBeTruthy();
    expect(failedBar).toBeUndefined();
    const successY = Number(successBar?.getAttribute("y") ?? Number.NaN);
    const remainingY = Number(remainingBar?.getAttribute("y") ?? Number.NaN);
    expect(Number.isFinite(successY)).toBe(true);
    expect(Number.isFinite(remainingY)).toBe(true);
    expect(successY).toBeLessThan(remainingY);
    // La barre verte Réussis reste strictement dans le tiers supérieur (jamais glissée sur Échoués).
    expect(remainingY - successY).toBeGreaterThanOrEqual(40);
    rerender(
      <WorkflowRunFlowChart
        state="running"
        stepCount={3}
        batchCompleted={150}
        batchFailed={50}
        batchTotal={300}
      />,
    );
    const width = (fill: string) =>
      Number(
        container
          .querySelector(`.recharts-bar-rectangle path[fill="var(--color-${fill})"]`)
          ?.getAttribute("width"),
      );
    expect(width("success")).toBeGreaterThan(0);
    expect(width("danger") / width("success")).toBeCloseTo(1 / 3, 1);
    expect(
      width("text-secondary") / width("success"),
      "FIAB-1486 (T8-12): cent éléments restants",
    ).toBeCloseTo(2 / 3, 1);
  });

  it("garantit une progression strictement monotone sans saut 0->50->0 ni yoyo 95->50 pendant un run multi-étapes (BUG-M139-WORKFLOW-PROGRESS-YOYO)", () => {
    const runIdA = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const runIdB = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    const observed: number[] = [];
    const readPct = () =>
      Number(screen.getByTestId("workflow-run-progress-bar").getAttribute("aria-valuenow") ?? "-1");

    const { rerender } = render(
      <WorkflowRunFlowChart runId={runIdA} state="prepared" stepCount={5} liveSteps={[]} />,
    );
    observed.push(readPct());
    expect(observed[observed.length - 1]).toBe(0);

    // 1. Démarrage `running` avant la première action observée : pas de saut artificiel à 50 %
    rerender(<WorkflowRunFlowChart runId={runIdA} state="running" stepCount={5} liveSteps={[]} />);
    observed.push(readPct());
    expect(observed[observed.length - 1]).toBeLessThanOrEqual(10);

    // 2. Première action en cours (0/5) : jamais de recul par rapport au démarrage
    rerender(
      <WorkflowRunFlowChart
        runId={runIdA}
        state="running"
        stepCount={5}
        liveSteps={[{ id: "s1", label: "Étape 1", state: "running" }]}
      />,
    );
    observed.push(readPct());

    // 3. Étapes 1..5 découvertes progressivement (même si stepCount était sous-estimé)
    rerender(
      <WorkflowRunFlowChart
        runId={runIdA}
        state="running"
        stepCount={1}
        liveSteps={[{ id: "s1", label: "Étape 1", state: "succeeded" }]}
      />,
    );
    observed.push(readPct());

    rerender(
      <WorkflowRunFlowChart
        runId={runIdA}
        state="running"
        stepCount={2}
        liveSteps={[
          { id: "s1", label: "Étape 1", state: "succeeded" },
          { id: "s2", label: "Étape 2", state: "running" },
        ]}
      />,
    );
    observed.push(readPct());

    // Aucun saut prématuré à 100 % avant l'état terminal
    for (const pct of observed) {
      expect(pct).toBeLessThanOrEqual(95);
    }

    // 4. État terminal réussi -> 100 %
    rerender(
      <WorkflowRunFlowChart
        runId={runIdA}
        state="succeeded"
        stepCount={5}
        liveSteps={[
          { id: "s1", label: "Étape 1", state: "succeeded" },
          { id: "s2", label: "Étape 2", state: "succeeded" },
          { id: "s3", label: "Étape 3", state: "succeeded" },
          { id: "s4", label: "Étape 4", state: "succeeded" },
          { id: "s5", label: "Étape 5", state: "succeeded" },
        ]}
      />,
    );
    observed.push(readPct());
    expect(observed[observed.length - 1]).toBe(100);

    // Vérification stricte de monotonicité (0 recul sur toute la séquence)
    for (let i = 1; i < observed.length; i += 1) {
      expect(observed[i]).toBeGreaterThanOrEqual(observed[i - 1] ?? 0);
    }

    // 5. Changement de runId : remise propre à 0 %
    rerender(
      <WorkflowRunFlowChart runId={runIdB} state="prepared" stepCount={25} liveSteps={[]} />,
    );
    expect(readPct()).toBe(0);
  });
});

it("une annulation en cours conserve le dernier avancement du même run", () => {
  const { rerender } = render(
    <WorkflowRunFlowChart
      runId="run-1"
      state="running"
      stepCount={2}
      liveSteps={[{ id: "s1", label: "Collecte", state: "succeeded" }]}
    />,
  );
  const bar = screen.getByTestId("workflow-run-progress-bar");
  expect(bar).toHaveAttribute("aria-valuenow", "50");
  rerender(<WorkflowRunFlowChart runId="run-1" state="cancelling" stepCount={2} />);
  expect(bar).toHaveAttribute("aria-valuenow", "50");
  expect(screen.getByText("Exécution").closest("li")).toHaveAttribute("data-status", "active");
  rerender(<WorkflowRunFlowChart runId="run-1" state="cancelled" stepCount={2} />);
  expect(bar).toHaveAttribute("aria-valuenow", "50");
  expect(screen.getByText("Exécution").closest("li")).toHaveAttribute("data-status", "failed");
  rerender(
    <WorkflowRunFlowChart
      runId="different"
      state="running"
      stepCount={2}
      liveSteps={[{ id: "s1", label: "Collecte", state: "running" }]}
    />,
  );
  expect(
    bar.getAttribute("aria-valuenow"),
    "FIAB-1483 (T8-09): progression du nouveau run sans préparation",
  ).toBe("0");
  rerender(<WorkflowRunFlowChart runId="run-2" state="prepared" stepCount={2} />);
  expect(bar).toHaveAttribute("aria-valuenow", "0");
});
