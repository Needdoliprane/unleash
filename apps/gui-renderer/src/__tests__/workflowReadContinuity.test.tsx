// SPDX-License-Identifier: Apache-2.0

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
import type { WorkflowStepProjection } from "../generated/WorkflowStepProjection";
import type { QueryResponse, TransportAdapter } from "../ipc/types";

const projectId = "11111111-1111-4111-8111-111111111111";
const runId = "22222222-2222-4222-8222-222222222222";
const stepId = "33333333-3333-4333-8333-333333333333";
const digest = "sha256:" + "a".repeat(64);

function response(state: string, facts: Record<string, unknown> = {}): QueryResponse {
  return {
    request_id: runId,
    watermark: null,
    result: {
      project_id: projectId,
      run_id: runId,
      state,
      purpose: "operational",
      revision: state === "running" ? 1 : 2,
      mission_id: "44444444-4444-4444-8444-444444444444",
      workflow_version_id: "wf.lots@1",
      definition_hash: digest,
      effective_bundle_hash: digest,
      steps: [{ step_id: stepId, definition_node_id: "traitement", state }],
      ...facts,
    },
  };
}

async function observe(read: () => Promise<QueryResponse>) {
  const close = vi.fn();
  const transport = {
    executeQuery: vi.fn((op: string) =>
      op === "GetRun" ? read() : Promise.resolve({ result: {} }),
    ),
    subscribeEvents: vi.fn(() => Promise.resolve({ close })),
    isConnected: () => true,
    submitCommand: vi.fn(),
    close: vi.fn(),
  } as unknown as TransportAdapter;
  await act(async () => {
    render(
      <WorkflowRunViewer transport={transport} projectId={projectId} runId={runId} daemonReady />,
    );
    await Promise.resolve();
  });
  return close;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it.each([
  ["succeeded", "failed", "failed"],
  ["failed", "succeeded", "failed"],
  ["succeeded", "cancelled", "failed"],
  ["succeeded", "succeeded", "succeeded"],
  ["failed", "failed", "failed"],
  ["succeeded", "running", "running"],
  ["succeeded", "ready", "pending"],
  ["queued", "succeeded", "pending"],
  ["failed", "queued", "failed"],
  ["ready", "failed", "failed"],
  ["failed", "running", "running"],
  ["running", "failed", "running"],
] as const)(
  "regroupe les itérations du nœud (%s puis %s) sans annoncer un succès prématuré",
  async (left, right, expected) => {
    const steps = [left, right].map((state, index) => ({
      step_id: index === 0 ? stepId : "55555555-5555-4555-8555-555555555555",
      definition_node_id: "traitement",
      iteration_vector: [2, index],
      step_attempt: 1,
      revision: 1,
      state,
    }));
    const complete = expected === "succeeded";
    const runState =
      right === "cancelled" ? "cancelled" : expected === "pending" ? "running" : expected;
    await observe(() => Promise.resolve(response(runState, { steps })));
    const strip = screen.getByTestId("workflow-live-steps-strip");
    expect(strip.children).toHaveLength(1);
    expect.soft(strip.firstElementChild).toHaveAttribute("data-step-state", expected);
    expect
      .soft(screen.getByTestId("workflow-run-flow-chart"))
      .toHaveTextContent(complete ? "1 / 1 étape terminée" : "0 / 1 étape terminée");
    expect
      .soft(screen.getByTestId("workflow-run-progress-bar"))
      .toHaveAttribute("aria-valuenow", complete ? "100" : "0");
  },
);

it.each([false, true])(
  "résout les tentatives du même vecteur avant les autres itérations, ordre inverse %s",
  async (reverse) => {
    const steps = [
      { step_id: stepId, state: "failed", step_attempt: 1, iteration_vector: [2, 0] },
      {
        step_id: "55555555-5555-4555-8555-555555555555",
        state: "succeeded",
        step_attempt: 2,
        iteration_vector: [2, 0],
      },
      {
        step_id: "66666666-6666-4666-8666-666666666666",
        state: "succeeded",
        step_attempt: 1,
        iteration_vector: [2, 1],
      },
    ].map((step) => ({ ...step, revision: 1, definition_node_id: "traitement" }));
    await observe(() =>
      Promise.resolve(response("succeeded", { steps: reverse ? steps.reverse() : steps })),
    );
    expect(screen.getByTestId("workflow-live-steps-strip").firstElementChild).toHaveAttribute(
      "data-step-state",
      "succeeded",
    );
    expect(screen.queryByTestId("workflow-active-step-callout")).toBeNull();
  },
);

it("conserve la réponse terminale d’une lecture plus lente que la période de suivi", async () => {
  vi.useFakeTimers();
  let resolveSlow!: (value: QueryResponse) => void;
  const slow = new Promise<QueryResponse>((resolve) => {
    resolveSlow = resolve;
  });
  const read = vi
    .fn(() => new Promise<QueryResponse>(() => {}))
    .mockResolvedValueOnce(response("running"))
    .mockReturnValueOnce(slow);
  const close = await observe(read);
  expect(screen.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "0");
  await act(() => vi.advanceTimersByTimeAsync(450));
  expect(read).toHaveBeenCalledTimes(2);
  await act(() => vi.advanceTimersByTimeAsync(850));
  await act(async () => {
    resolveSlow(response("succeeded"));
    await slow;
  });
  expect(screen.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "100");
  expect(close).toHaveBeenCalledTimes(1);
  await act(() => vi.advanceTimersByTimeAsync(1000));
  expect(read).toHaveBeenCalledTimes(2);
});

it("le compteur du lot courant conserve le nombre réellement traité (FIAB-1484)", async () => {
  await observe(() =>
    Promise.resolve(
      response("running", {
        for_each_cursors: [
          {
            step_id: stepId,
            loop_id: "lots",
            item_count: 5,
            next_index: 2,
            batch_start: 2,
            phase: "body",
          },
        ],
      }),
    ),
  );
  const detail = screen.getByTestId("workflow-active-step-callout");
  expect(detail.textContent, "FIAB-1484 (T8-10): progression du lot dans l’étape active").toContain(
    "2 / 5",
  );
  expect(screen.getByTestId("run-foreach-progress")).toHaveTextContent("2 / 5");
});

it.each(["running", "failed", "cancelled", "succeeded"])(
  "un compteur 2 sur 2 ne remplace pas l’état %s du dernier lot",
  async (state) => {
    await observe(() =>
      Promise.resolve(
        response(state, {
          for_each_cursors: [
            {
              step_id: stepId,
              loop_id: "lots",
              item_count: 2,
              next_index: 2,
              batch_start: state === "succeeded" ? 2 : 0,
              phase: state === "succeeded" ? "body" : "after_batch",
            },
          ],
        }),
      ),
    );
    const strip = screen.getByTestId("workflow-live-steps-strip");
    expect(strip.children).toHaveLength(1);
    expect(strip.firstElementChild).toHaveAttribute(
      "data-step-state",
      state === "cancelled" ? "failed" : state,
    );
  },
);

it.each([
  ["awaiting_decision", undefined, "awaiting_decision", "Décision requise"],
  ["blocked", undefined, "blocked", "Bloqué"],
  ["waiting_evidence", undefined, "waiting_evidence", "Preuve attendue"],
  ["running", undefined, "running", "En cours"],
  ["running", true, "awaiting_approval", "Approbation requise"],
  ["blocked", true, "awaiting_approval", "Approbation requise"],
] as const)(
  "le bandeau conserve le motif de %s avec approval_required=%s",
  async (state, approval, expected, label) => {
    const step: WorkflowStepProjection = {
      step_id: stepId,
      definition_node_id: "traitement",
      iteration_vector: [],
      step_attempt: 1,
      revision: 1,
      state,
      ...(approval ? { approval_required: approval } : {}),
    };
    await observe(() => Promise.resolve(response("running", { steps: [step] })));
    const detail = screen.getByTestId("workflow-active-step-callout");
    expect(detail).toHaveTextContent(label);
    expect(detail).toHaveAttribute("data-step-state", expected);
    expect(screen.getByTestId("workflow-live-steps-strip").firstElementChild).toHaveAttribute(
      "data-step-state",
      expected,
    );
    if (!approval) expect(detail).not.toHaveTextContent("Approbation");
  },
);

it("conserve l’issue inconnue d’une action sans projection d’étape", async () => {
  await observe(() =>
    Promise.resolve(
      response("blocked", {
        steps: [],
        replay_actions: [
          { action_id: stepId, definition_node_id: "traitement", state: "outcome_unknown" },
        ],
      }),
    ),
  );
  expect(screen.getByTestId("workflow-active-step-callout")).toHaveTextContent("Issue inconnue");
  expect(screen.getByTestId("workflow-live-steps-strip").firstElementChild).toHaveAttribute(
    "data-step-state",
    "outcome_unknown",
  );
});
