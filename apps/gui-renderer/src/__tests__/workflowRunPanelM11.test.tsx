// SPDX-License-Identifier: Apache-2.0
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
import type { GuiCommandInput, TransportAdapter } from "../ipc/types";

const PROJECT_ID = "00000000-0000-4000-8000-000000000101";
const RUN_ID = "00000000-0000-4000-8000-000000000202";
const MISSION_ID = "00000000-0000-4000-8000-000000000303";

function makeRunPayload(overrides: Record<string, unknown> = {}) {
  return {
    project_id: PROJECT_ID,
    run_id: RUN_ID,
    mission_id: MISSION_ID,
    workflow_version_id: "wv-m11-1",
    definition_hash: "sha256:def1",
    effective_bundle_hash: "sha256:bundle1",
    preview_digest: "sha256:preview-v1",
    purpose: "operational",
    state: "prepared",
    revision: 1,
    plan: { schema_version: 1 },
    for_each_cursors: [],
    replay_workers: [],
    ...overrides,
  };
}

function makeTransport(
  getRunResponses: Array<Record<string, unknown>>,
  submitImpl: (op: string, input: GuiCommandInput) => Promise<unknown>,
): TransportAdapter {
  let getRunCalls = 0;
  return {
    hello: vi.fn(),
    executeQuery: vi.fn((op) => {
      if (op === "GetRun") {
        const idx = Math.min(getRunCalls, getRunResponses.length - 1);
        getRunCalls += 1;
        return Promise.resolve({
          result: getRunResponses[idx],
          watermark: { stream_id: "00000000-0000-4000-8000-000000000999", sequence: idx + 1 },
        });
      }
      return Promise.resolve({ result: [], watermark: { stream_id: "s", sequence: 1 } });
    }),
    submitCommand: vi.fn(submitImpl as TransportAdapter["submitCommand"]),
    renderMarkdown: vi.fn(),
    subscribeEvents: vi.fn(() => Promise.resolve({ close: vi.fn() })),
    listExposedOperations: vi.fn(() => Promise.resolve([])),
  } as unknown as TransportAdapter;
}

afterEach(() => {
  cleanup();
});

describe("WorkflowRunPanel Mandat Actif 11 Lot 3.3", () => {
  it("retries StartRun with the refreshed preview_digest after STALE_EVIDENCE on the same revision", async () => {
    const submitted: GuiCommandInput[] = [];
    let attempt = 0;
    const transport = makeTransport(
      [
        makeRunPayload({ revision: 1, preview_digest: "sha256:stale-digest" }),
        makeRunPayload({ revision: 1, preview_digest: "sha256:fresh-digest" }),
        makeRunPayload({ revision: 2, state: "running", preview_digest: "sha256:fresh-digest" }),
      ],
      (_op, input) => {
        submitted.push(input);
        attempt += 1;
        if (attempt === 1) {
          const err = Object.assign(new Error("expected_preview_digest diverge"), {
            code: "ContractViolation",
            reason_code: "STALE_EVIDENCE",
            retry_class: "after_refresh",
          });
          return Promise.reject(err);
        }
        return Promise.resolve({
          command_id: input.command_id,
          aggregate_id: input.aggregate_id,
          new_revision: 2,
          state: "completed",
        });
      },
    );

    render(<WorkflowRunViewer transport={transport} projectId={PROJECT_ID} runId={RUN_ID} />);

    const startBtn = await screen.findByRole("button", { name: "Démarrer le run" });
    fireEvent.click(startBtn);

    await waitFor(() => {
      expect(submitted).toHaveLength(1);
      expect(submitted[0]?.payload).toEqual({ expected_preview_digest: "sha256:stale-digest" });
    });

    await screen.findByText(/aperçu préparé du run a changé/i);
    const retryBtn = await screen.findByRole("button", { name: "Démarrer le run" });
    fireEvent.click(retryBtn);

    await waitFor(() => {
      expect(submitted).toHaveLength(2);
      expect(submitted[1]?.payload).toEqual({ expected_preview_digest: "sha256:fresh-digest" });
      expect(submitted[1]?.command_id).not.toBe(submitted[0]?.command_id);
    });
  });

  it("does not count ended or failed replay_workers as active", async () => {
    const transport = makeTransport(
      [
        makeRunPayload({
          state: "succeeded",
          revision: 3,
          replay_workers: [
            { replay_worker_id: "w-1", state: "ended" },
            { replay_worker_id: "w-2", state: "failed" },
            { replay_worker_id: "w-3", state: "fenced" },
          ],
        }),
      ],
      () => Promise.resolve({}),
    );

    render(<WorkflowRunViewer transport={transport} projectId={PROJECT_ID} runId={RUN_ID} />);

    await screen.findByTestId("workflow-run-state");
    expect(screen.queryByText("Workers de replay actifs")).toBeNull();
    expect(screen.getByText("Workers de replay observés").nextElementSibling?.textContent).toBe(
      "3",
    );
  });

  it("reports all observed workers without labelling queued or ended workers active", async () => {
    const transport = makeTransport(
      [
        makeRunPayload({
          state: "running",
          revision: 2,
          replay_workers: [
            { replay_worker_id: "w-1", state: "ended" },
            { replay_worker_id: "w-2", state: "running" },
            { replay_worker_id: "w-3", state: "queued" },
            { replay_worker_id: "w-4", state: "failed" },
          ],
        }),
      ],
      () => Promise.resolve({}),
    );

    render(<WorkflowRunViewer transport={transport} projectId={PROJECT_ID} runId={RUN_ID} />);

    await screen.findByTestId("workflow-run-state");
    expect(screen.queryByText("Workers de replay actifs")).toBeNull();
    const label = screen.getByText("Workers de replay observés");
    expect(label.nextElementSibling?.textContent).toBe("4");
  });
});
