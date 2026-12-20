// SPDX-License-Identifier: Apache-2.0

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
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
