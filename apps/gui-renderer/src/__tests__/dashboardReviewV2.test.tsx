// SPDX-License-Identifier: Apache-2.0
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { OverviewActivity } from "../spaces/OverviewSignals";
import { decodeDaemonOverview } from "../ipc/connectedProjections";

describe("REQ-UI-001 — revue de l’état réellement actionnable", () => {
  it("sépare les configurations appliquées des brouillons à reprendre et propose leur consultation", async () => {
    const user = userEvent.setup();
    const resume = vi.fn();
    const overview = decodeDaemonOverview({
      guided_setup_drafts: [
        {
          draft_id: "done",
          name: "Configuration terminée",
          state: "applied",
          revision: 3,
          template_version_id: "template",
        },
        {
          draft_id: "work",
          name: "Configuration à finir",
          state: "draft",
          revision: 2,
          template_version_id: "template",
        },
      ],
    });
    render(
      <OverviewActivity
        overview={overview}
        alerts={{ state: "ready", data: [] }}
        recovery={{ state: "ready", data: { actions: [], blockedRuns: [] } }}
        projects={[]}
        projectId={null}
        refresh={vi.fn()}
        onReviewApprovals={vi.fn()}
        onOpenActivity={vi.fn()}
        onResumeDraft={resume}
      />,
    );
    const pending = screen.getByRole("region", { name: "Tâches et approbations en attente" });
    expect(within(pending).queryByText("Configuration terminée")).not.toBeInTheDocument();
    expect(within(pending).getByText("Configuration à finir")).toBeVisible();
    await user.click(within(pending).getByRole("button", { name: "Reprendre" }));
    expect(resume).toHaveBeenLastCalledWith(expect.objectContaining({ draftId: "work" }));
    await user.click(screen.getByText("Configurations appliquées"));
    expect(screen.getByText("Configuration terminée")).toBeVisible();
    expect(screen.getByText("Appliquée")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Consulter" }));
    expect(resume).toHaveBeenLastCalledWith(expect.objectContaining({ draftId: "done" }));
  });
});
