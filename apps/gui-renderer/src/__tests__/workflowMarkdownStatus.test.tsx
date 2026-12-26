// SPDX-License-Identifier: Apache-2.0
import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("annonce un export Markdown impossible, puis retire l’alerte au nouvel essai", async () => {
  const project = "00000000-0000-4000-8000-000000000101";
  const empty = { request_id: project, watermark: null, result: { items: [] } };
  const bus = new FixtureTransport({
    queries: { ListWorkflows: empty, ListRuns: empty, SearchRoles: empty },
  });
  await act(async () => {
    render(<WorkflowDraftsSection transport={bus} projectId={project} onNavigateRuns={vi.fn()} />);
    await Promise.resolve();
  });
  const trigger = screen.getByTestId("workflow-export-markdown");
  let available = false;
  const revoke = vi.fn();
  const files: string[] = [];
  vi.stubGlobal(
    "URL",
    class extends URL {
      static override createObjectURL() {
        if (!available) throw new Error("Export impossible");
        return "blob:parcours";
      }
      static override revokeObjectURL = revoke;
    },
  );
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    files.push(this.download);
  });
  vi.useFakeTimers();
  fireEvent.click(trigger);
  expect(files).toEqual([]);
  expect(revoke).not.toHaveBeenCalled();
  expect(screen.getByText(/téléchargement Markdown a échoué/)).toHaveAttribute("role", "alert");
  available = true;
  fireEvent.click(trigger);
  expect(files).toEqual(["unleash-workflow-workflow-sample.md"]);
  expect(screen.queryByText(/téléchargement Markdown a échoué/)).toBeNull();
  vi.advanceTimersByTime(1100);
  expect(revoke).toHaveBeenCalledExactlyOnceWith("blob:parcours");
  expect(bus.commands("CreateWorkflowDraft")).toHaveLength(0);
  expect(bus.commands("SaveWorkflowDraft")).toHaveLength(0);
});
