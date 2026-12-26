// SPDX-License-Identifier: Apache-2.0
// Mandate M202 (185-R2) — 13 GUI renderer plan fixes (FIAB-533, 534, 606..610, 612..614, 616, 618, 619).
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { eventDate } from "../components/hierarchyData";
import { HumanTime } from "../components/ui/HumanTime";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import { WorkflowScaleWorkbench } from "../components/workflows/WorkflowScaleWorkbench";
import {
  WORKFLOW_TIER_PRESETS,
  buildWorkflowTierDocument,
  duplicateWorkflowStepAtPath,
  parseImportedWorkflowJson,
  summarizeWorkflowScale,
} from "../components/workflows/workflowTierPresets";
import { ProjectContext } from "../ipc/projectContext";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { WorkflowsSpace } from "../spaces/WorkflowsSpace";
import { relativeChatDate } from "../spaces/chat/chatViews";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_A = "00000000-0000-4000-8000-000000000101";
const PROJECT_B = "00000000-0000-4000-8000-000000000102";
const REPORT_ID = "00000000-0000-4000-8000-000000000301";
const DIGEST = `sha256:${"ab".repeat(32)}`;
const SCHEMA_ID_PATTERN = /^[a-z0-9]+(?:[._-][a-z0-9]+)*$/u;

type DraftState = {
  project: string;
  id: string;
  revision: number;
  source: string;
};

function okQuery(result: unknown): QueryResponse {
  return {
    request_id: PROJECT_A,
    watermark: null,
    result,
  };
}

function okReceipt(
  command: GuiCommandInput,
  revision = 1,
  resultRef?: string,
  state: CommandReceipt["state"] = "completed",
): CommandReceipt {
  return {
    receipt_id: REPORT_ID,
    command_id: command.command_id,
    aggregate_id: command.aggregate_id,
    accepted_at: "2026-12-01T10:00:00Z",
    new_revision: revision,
    operation_id: null,
    state,
    event_cursor: { stream_id: command.project_id ?? PROJECT_A, sequence: revision },
    ...(resultRef ? { result_ref: resultRef } : {}),
  };
}

function createDraftFixture(opts?: {
  readonly catalogue?: readonly Record<string, unknown>[];
  readonly createDraftOverride?: (input: GuiCommandInput) => CommandReceipt;
}) {
  const state: DraftState = { project: PROJECT_A, id: "", revision: 0, source: "" };
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: ({ payload }) => {
        const req = payload as { visibility?: string };
        return okQuery({
          items: req.visibility === "draft" ? [] : (opts?.catalogue ?? []),
        });
      },
      ListRuns: okQuery({ items: [] }),
      SearchRoles: okQuery({ items: [] }),
      ListProjects: okQuery({
        items: [
          { project_id: PROJECT_A, name: "Atlas", revision: 1 },
          { project_id: PROJECT_B, name: "Boréal", revision: 1 },
        ],
      }),
      GetWorkflowValidation: () =>
        okQuery({
          project_id: state.project,
          draft_id: state.id,
          draft_revision: state.revision,
          validation_report_id: REPORT_ID,
          status: "valid",
          normalized_digest: DIGEST,
          diagnostics: [],
        }),
    },
    commands: {
      CreateWorkflowDraft: (input) => {
        if (opts?.createDraftOverride) {
          return opts.createDraftOverride(input);
        }
        const source = input.payload.source as { text?: string } | undefined;
        state.id = input.aggregate_id;
        state.project = input.project_id ?? PROJECT_A;
        state.revision = 1;
        state.source = source?.text ?? "";
        return okReceipt(input, 1, `workflow-draft:${state.id}`);
      },
      SaveWorkflowDraft: (input) => {
        state.source = typeof input.payload.text === "string" ? input.payload.text : "";
        state.revision += 1;
        return okReceipt(input, state.revision, `workflow-draft:${input.aggregate_id}`);
      },
      ValidateWorkflowDraft: (input) =>
        okReceipt(input, state.revision, `workflow-validation:${REPORT_ID}`),
      PublishWorkflowVersion: (input) => okReceipt(input, state.revision, undefined, "completed"),
    },
  });
  return { transport, state };
}

async function waitForWorkflowControl(id: string) {
  await waitFor(() => {
    expect(screen.getByTestId(id)).toBeEnabled();
  });
}

function getSourceEditor(): HTMLTextAreaElement {
  const el = screen.getByLabelText(/^Définition du workflow/u);
  if (!(el instanceof HTMLTextAreaElement)) {
    throw new Error("Expected workflow source textarea");
  }
  return el;
}

async function publishDraftAndInspect(transport: FixtureTransport, state: DraftState) {
  if (screen.getByTestId("workflow-scale-validation-status").textContent !== "Validé") {
    fireEvent.click(screen.getByTestId("workflow-dry-run-button"));
    await waitFor(() => {
      expect(screen.getByTestId("workflow-scale-validation-status")).toHaveTextContent("Validé");
    });
  }
  fireEvent.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));
  const publishBtn = screen.getByRole("button", { name: "Publier version" });
  expect(publishBtn).toBeEnabled();
  const beforeCount = transport.commands("PublishWorkflowVersion").length;
  fireEvent.click(publishBtn);
  await waitFor(() => {
    expect(transport.commands("PublishWorkflowVersion")).toHaveLength(beforeCount + 1);
  });
  const payload = transport.commands("PublishWorkflowVersion").at(-1)?.request.payload as {
    workflow_id: string;
    expected_previous_version: number;
    draft_id: string;
    draft_revision: number;
  };
  const saved = JSON.parse(state.source) as { workflow_id: string; version: number };
  expect(payload.draft_id).toBe(state.id);
  expect(payload.draft_revision).toBe(state.revision);
  return { payload, saved };
}

async function captureDownloadedText(buttonTestId: string): Promise<string> {
  const blobs: Blob[] = [];
  const clickSpy = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  const originalCreate = URL.createObjectURL.bind(URL);
  const originalRevoke = URL.revokeObjectURL.bind(URL);
  URL.createObjectURL = (blob: Blob | MediaSource) => {
    if (blob instanceof Blob) blobs.push(blob);
    return "blob:m202-test";
  };
  URL.revokeObjectURL = () => {};
  try {
    fireEvent.click(screen.getByTestId(buttonTestId));
    const blob = blobs[0];
    if (!blob) throw new Error(`No Blob captured for ${buttonTestId}`);
    return await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onerror = () => {
        reject(new Error("FileReader failed"));
      };
      reader.onload = () => {
        if (typeof reader.result === "string") resolve(reader.result);
        else reject(new Error("Downloaded content was not text"));
      };
      reader.readAsText(blob);
    });
  } finally {
    URL.createObjectURL = originalCreate;
    URL.revokeObjectURL = originalRevoke;
    clickSpy.mockRestore();
  }
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("M202 185-R2 qualiteweb & unleashui plans", () => {
  it("FIAB-533: formats positive microUSD workflow budgets with 2..6 fr-FR currency decimals instead of $0.00", () => {
    const cases: readonly (readonly [number, string])[] = [
      [0, "0,00"],
      [1, "0,000001"],
      [1000, "0,001"],
      [4999, "0,004999"],
      [5001, "0,005001"],
      [250000, "0,25"],
      [1234567, "1,234567"],
    ];

    for (const [micro, expectedFragment] of cases) {
      const workflow = buildWorkflowTierDocument(WORKFLOW_TIER_PRESETS[0], {
        policy: micro > 0 ? "allowed_bounded" : "forbidden",
      });
      const budget = workflow.budget as Record<string, unknown>;
      budget.max_cost_microusd = micro;
      const parsed = parseImportedWorkflowJson(JSON.stringify(workflow));
      expect(parsed.ok).toBe(true);
      if (!parsed.ok) continue;

      const summary = summarizeWorkflowScale(parsed.document);
      expect(summary.maxCostUsd).toContain(expectedFragment);

      const numericPart = summary.maxCostUsd.replaceAll(/[^0-9.,]/g, "").replace(",", ".");
      const shownValue = Number(numericPart);
      expect(Math.round(shownValue * 1e6)).toBe(micro);
      if (micro > 0) {
        expect(shownValue).toBeGreaterThan(0);
      }

      const { unmount } = render(
        <WorkflowScaleWorkbench
          definition={parsed.document}
          sourceText={parsed.formattedJson}
          dryRunReport={null}
          validationStatusLabel="En attente"
          onDryRun={() => {}}
          onImportWorkflowJson={() => {}}
          onUpdateDocument={() => {}}
          onCloneWorkflow={() => {}}
        />,
      );
      expect(screen.getByTestId("workflow-scale-summary").textContent).toContain(
        summary.maxCostUsd,
      );
      unmount();
    }
  });

  it("FIAB-534: computes day labels from local civil day index across midnight and DST in HumanTime, hierarchyData and chatViews", () => {
    const cases: readonly (readonly [string, string, string])[] = [
      ["2026-01-03T00:10:00", "2026-01-01T23:50:00", "avant-hier"],
      ["2026-01-03T23:55:00", "2026-01-02T00:01:00", "hier"],
      ["2026-01-03T23:55:00", "2026-01-03T00:01:00", "même jour"],
      ["2026-10-25T23:59:00", "2026-10-25T00:00:00", "même jour"],
      ["2026-01-03T13:00:00", "2026-01-02T13:00:00", "hier"],
      ["2026-01-03T13:00:00", "2026-01-01T13:00:00", "avant-hier"],
      ["2026-01-03T13:00:00", "2026-01-03T12:00:00", "même jour"],
    ];

    const nowSpy = vi.spyOn(Date, "now");
    for (const [nowStr, valueStr, expected] of cases) {
      const nowMs = Date.parse(nowStr);
      const valueIso = new Date(valueStr).toISOString();
      nowSpy.mockReturnValue(nowMs);

      const { container, unmount } = render(<HumanTime value={valueIso} />);
      const humanLabel = container.textContent.trim();
      unmount();

      const hierarchyLabel = eventDate(valueIso)?.relative ?? "";
      const chatLabel = relativeChatDate(Date.parse(valueIso), nowMs);

      for (const [target, shown] of [
        ["HumanTime", humanLabel],
        ["eventDate", hierarchyLabel],
        ["relativeChatDate", chatLabel],
      ] as const) {
        if (expected === "même jour") {
          expect(shown, `${target} @ ${nowStr} vs ${valueStr}`).toMatch(
            /(heure|\sh|aujourd’hui|aujourd'hui)/u,
          );
          expect(shown, `${target} @ ${nowStr} vs ${valueStr}`).not.toContain("hier");
        } else {
          expect(shown, `${target} @ ${nowStr} vs ${valueStr}`).toBe(expected);
        }
      }
    }
  });

  it("FIAB-606: synchronizes publish workflow_id and expected_previous_version after cloning a draft or editing workflow_id in JSON", async () => {
    // Path A: cloning reuses activateDraftSource with version 1 and synchronized workflow_id
    const cloneFixture = createDraftFixture();
    const { unmount } = render(
      <WorkflowDraftsSection
        transport={cloneFixture.transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );

    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(cloneFixture.state.revision).toBe(1);
    });
    const initialDoc = JSON.parse(cloneFixture.state.source) as { workflow_id: string };

    await waitForWorkflowControl("workflow-clone-button");
    fireEvent.click(screen.getByTestId("workflow-clone-button"));
    await waitFor(() => {
      expect(cloneFixture.transport.commands("CreateWorkflowDraft")).toHaveLength(2);
    });
    const clonedDoc = JSON.parse(cloneFixture.state.source) as {
      workflow_id: string;
      version: number;
    };
    expect(clonedDoc.workflow_id).not.toBe(initialDoc.workflow_id);
    expect(clonedDoc.version).toBe(1);

    const clonedPublish = await publishDraftAndInspect(cloneFixture.transport, cloneFixture.state);
    expect(clonedPublish.payload.workflow_id).toBe(clonedPublish.saved.workflow_id);
    expect(clonedPublish.saved.version).toBe(clonedPublish.payload.expected_previous_version + 1);
    unmount();

    // Path B: editing workflow_id in raw JSON synchronizes workflowId & expectedPrevVersion
    const editFixture = createDraftFixture();
    render(
      <WorkflowDraftsSection
        transport={editFixture.transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );
    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(editFixture.state.revision).toBe(1);
    });
    const editor = getSourceEditor();
    const details = editor.closest("details");
    if (details) details.open = true;
    const editedDoc = {
      ...(JSON.parse(editFixture.state.source) as Record<string, unknown>),
      workflow_id: "wf.chiffres",
    };
    fireEvent.change(editor, { target: { value: JSON.stringify(editedDoc, null, 2) } });

    const editedPublish = await publishDraftAndInspect(editFixture.transport, editFixture.state);
    expect(editFixture.transport.commands("SaveWorkflowDraft")).toHaveLength(1);
    expect(editedPublish.saved.workflow_id).toBe("wf.chiffres");
    expect(editedPublish.payload.workflow_id).toBe("wf.chiffres");
    expect(editedPublish.payload.expected_previous_version).toBe(0);
  });

  it("FIAB-607: renumbers an imported workflow version to 1 when the ready project catalog is empty", async () => {
    const { transport, state } = createDraftFixture({ catalogue: [] });
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );

    await waitFor(() => {
      expect(transport.queries("ListWorkflows").length).toBeGreaterThanOrEqual(1);
    });
    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(state.revision).toBe(1);
    });

    const v5Doc = {
      ...(JSON.parse(state.source) as Record<string, unknown>),
      workflow_id: "wf.finance",
      version: 5,
    };
    await waitForWorkflowControl("workflow-import-json-toggle");
    fireEvent.click(screen.getByTestId("workflow-import-json-toggle"));
    fireEvent.change(screen.getByTestId("workflow-import-textarea"), {
      target: { value: JSON.stringify(v5Doc, null, 2) },
    });
    fireEvent.click(screen.getByTestId("workflow-import-submit"));

    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(2);
      expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(1);
    });

    const published = await publishDraftAndInspect(transport, state);
    expect(published.payload.workflow_id).toBe("wf.finance");
    expect(published.payload.expected_previous_version).toBe(0);
    expect(published.saved.version).toBe(1);
  });

  it("FIAB-608: resets WorkflowCreationWizard chosenProjectId to initialProjectId when reopened for another project", async () => {
    const { transport } = createDraftFixture();
    const renderWizard = (isOpen: boolean, initialProjectId: string | null) => (
      <WorkflowCreationWizard
        transport={transport}
        onCreated={() => {}}
        onClose={() => {}}
        isOpen={isOpen}
        initialProjectId={initialProjectId}
      />
    );

    const { rerender } = render(renderWizard(true, PROJECT_A));
    fireEvent.click(screen.getByTestId("workflow-template-tier-1-debutant"));
    fireEvent.click(screen.getByTestId("workflow-wizard-next"));

    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: /Projet cible/u })).toHaveValue("Atlas");
    });

    rerender(renderWizard(false, PROJECT_A));
    rerender(renderWizard(false, PROJECT_B));
    rerender(renderWizard(true, PROJECT_B));

    fireEvent.click(screen.getByTestId("workflow-template-tier-1-debutant"));
    fireEvent.click(screen.getByTestId("workflow-wizard-next"));

    await waitFor(() => {
      expect(screen.getByRole("combobox", { name: /Projet cible/u })).toHaveValue("Boréal");
    });

    fireEvent.click(screen.getByTestId("workflow-wizard-save"));
    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
      expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(1);
    });

    expect(transport.commands("CreateWorkflowDraft")[0]?.request.project_id).toBe(PROJECT_B);
    expect(transport.commands("ValidateWorkflowDraft")[0]?.request.project_id).toBe(PROJECT_B);
  });

  it("FIAB-609: scopes createdDraft to its originating project so switching projects never reopens or validates another project's draft", async () => {
    const { transport, state } = createDraftFixture();
    const renderSpace = (projectId: string) => (
      <ProjectContext.Provider value={{ projectId, setProjectId: () => {}, workspace: null }}>
        <WorkflowsSpace transport={transport} initialView="drafts" />
      </ProjectContext.Provider>
    );

    const { rerender } = render(renderSpace(PROJECT_A));
    fireEvent.click(screen.getByTestId("workflow-wizard-open"));
    fireEvent.click(screen.getByTestId("workflow-template-tier-1-debutant"));
    fireEvent.click(screen.getByTestId("workflow-wizard-next"));
    fireEvent.click(screen.getByTestId("workflow-wizard-save"));

    await waitFor(() => {
      expect(state.id).not.toBe("");
      expect(screen.getByTestId(`workflow-draft-duplicate-${state.id}`)).toBeInTheDocument();
    });
    const atlasDraftId = state.id;
    expect(state.project).toBe(PROJECT_A);

    rerender(renderSpace(PROJECT_B));
    await waitFor(() => {
      expect(transport.queries("ListWorkflows").at(-1)?.request.project_id).toBe(PROJECT_B);
    });

    expect(screen.queryByTestId(`workflow-draft-duplicate-${atlasDraftId}`)).toBeNull();
    const crossProjectValidations = transport
      .commands("ValidateWorkflowDraft")
      .filter(
        (cmd) =>
          cmd.request.project_id === PROJECT_B && cmd.request.payload.draft_id === atlasDraftId,
      );
    expect(crossProjectValidations).toHaveLength(0);

    // Returning to Atlas must not resurrect the already-consumed draft
    rerender(renderSpace(PROJECT_A));
    await waitFor(() => {
      expect(transport.queries("ListWorkflows").at(-1)?.request.project_id).toBe(PROJECT_A);
    });
    expect(screen.queryByTestId(`workflow-draft-duplicate-${atlasDraftId}`)).toBeNull();
  });

  it("FIAB-610: ignores stale file.text() resolutions when a newer file is selected, edited manually, closed, or applied", async () => {
    const { transport, state } = createDraftFixture();
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );

    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(state.revision).toBe(1);
    });

    await waitForWorkflowControl("workflow-import-json-toggle");
    fireEvent.click(screen.getByTestId("workflow-import-json-toggle"));
    const panel = screen.getByTestId("workflow-import-panel");
    const fileInput = panel.querySelector("input[type=file]");
    if (!(fileInput instanceof HTMLInputElement)) {
      throw new Error("Missing file input");
    }

    let resolveEarly: ((value: string) => void) | undefined;
    const earlyPromise = new Promise<string>((resolve) => {
      resolveEarly = resolve;
    });
    const base = JSON.parse(state.source) as Record<string, unknown>;
    const earlierText = JSON.stringify({ ...base, workflow_id: "wf.fichier.a", name: "Version A" });
    const laterText = JSON.stringify({ ...base, workflow_id: "wf.fichier.b", name: "Version B" });
    const fileA = new File([earlierText], "A.json", { type: "application/json" });
    const fileB = new File([laterText], "B.json", { type: "application/json" });
    Object.defineProperty(fileA, "text", { value: () => earlyPromise });
    Object.defineProperty(fileB, "text", { value: () => Promise.resolve(laterText) });

    fireEvent.change(fileInput, { target: { files: [fileA] } });
    fireEvent.change(fileInput, { target: { files: [fileB] } });

    await waitFor(() => {
      expect(screen.getByTestId("workflow-import-textarea")).toHaveValue(laterText);
    });

    await act(async () => {
      resolveEarly?.(earlierText);
      await Promise.resolve();
    });

    const textarea = screen.getByTestId("workflow-import-textarea");
    if (!(textarea instanceof HTMLTextAreaElement)) {
      throw new Error("Missing import textarea");
    }
    expect((JSON.parse(textarea.value) as { workflow_id: string }).workflow_id).toBe(
      "wf.fichier.b",
    );

    // Manual edit must also invalidate a pending file.text() resolution
    let resolveManualRace: ((value: string) => void) | undefined;
    const manualRacePromise = new Promise<string>((resolve) => {
      resolveManualRace = resolve;
    });
    const manualText = JSON.stringify({
      ...base,
      workflow_id: "wf.fichier.b",
      name: "Version B manuelle",
    });
    const staleFile = new File([earlierText], "stale.json", { type: "application/json" });
    Object.defineProperty(staleFile, "text", { value: () => manualRacePromise });
    fireEvent.change(fileInput, { target: { files: [staleFile] } });
    fireEvent.change(textarea, { target: { value: manualText } });
    await act(async () => {
      resolveManualRace?.(earlierText);
      await Promise.resolve();
    });
    expect((JSON.parse(textarea.value) as { workflow_id: string }).workflow_id).toBe(
      "wf.fichier.b",
    );

    fireEvent.click(screen.getByTestId("workflow-import-submit"));
    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(2);
    });
    const submittedSource = transport.commands("CreateWorkflowDraft").at(-1)?.request.payload
      .source as { text: string };
    expect((JSON.parse(submittedSource.text) as { workflow_id: string }).workflow_id).toBe(
      "wf.fichier.b",
    );
  });

  it("FIAB-612: exports all flattened visible workflow steps and step count in Markdown", async () => {
    const { transport, state } = createDraftFixture();
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );

    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(state.revision).toBe(1);
      expect(screen.getByTestId("workflow-scale-summary")).toHaveTextContent("2 actions");
    });

    let markdown = "";
    await act(async () => {
      markdown = await captureDownloadedText("workflow-export-markdown");
    });
    const summarySection = markdown.split("## Définition complète")[0] ?? "";
    const parsed = JSON.parse(state.source) as {
      body: { steps: { inputs: { label: { value: string } } }[] };
    };
    const expectedLabels = parsed.body.steps.map((s) => s.inputs.label.value);
    const countMatch = /Nombre d’étapes\*\* : (\d+)/u.exec(summarySection);

    expect(Number(countMatch?.[1])).toBe(2);
    for (const label of expectedLabels) {
      expect(summarySection).toContain(label);
    }
  });

  it("FIAB-613: blocks workflow JSON import submission while a blocking command is pending or project editing is disabled", async () => {
    const { transport, state } = createDraftFixture();
    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );

    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(state.revision).toBe(1);
    });

    await waitForWorkflowControl("workflow-import-json-toggle");
    fireEvent.click(screen.getByTestId("workflow-import-json-toggle"));
    const incoming = JSON.stringify({
      ...(JSON.parse(state.source) as Record<string, unknown>),
      workflow_id: "wf.new",
      name: "Replacement",
    });
    fireEvent.change(screen.getByTestId("workflow-import-textarea"), {
      target: { value: incoming },
    });

    transport.hold("ValidateWorkflowDraft");
    fireEvent.click(screen.getByTestId("workflow-dry-run-button"));
    await waitFor(() => {
      expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(1);
    });

    expect(screen.getByTestId("workflow-import-json-toggle")).toBeDisabled();
    expect(screen.getByTestId("workflow-import-submit")).toBeDisabled();

    fireEvent.click(screen.getByTestId("workflow-import-submit"));
    expect((JSON.parse(getSourceEditor().value) as { workflow_id: string }).workflow_id).toBe(
      "wf.palier1.debutant",
    );
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);

    await act(async () => {
      await transport.release("ValidateWorkflowDraft");
    });

    await waitFor(() => {
      expect(screen.getByTestId("workflow-import-submit")).toBeEnabled();
    });

    fireEvent.click(screen.getByTestId("workflow-import-submit"));
    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(2);
      expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(2);
    });
  });

  it("FIAB-614: keeps duplicated step IDs within 128 characters and strips trailing separators before appending _copie suffixes", () => {
    const doc = buildWorkflowTierDocument(WORKFLOW_TIER_PRESETS[0]);
    const body = doc.body as { steps: Record<string, unknown>[] };
    const firstStep = body.steps[0];
    if (!firstStep) throw new Error("Missing first step");
    firstStep.id = "a".repeat(128);

    const firstDup = duplicateWorkflowStepAtPath(doc, "/body/steps/0");
    expect(firstDup).not.toBeNull();
    if (!firstDup) return;
    const secondDup = duplicateWorkflowStepAtPath(firstDup.document, "/body/steps/0");
    expect(secondDup).not.toBeNull();
    if (!secondDup) return;

    const resultSteps = (secondDup.document.body as { steps: { id: string }[] }).steps;
    const ids = resultSteps.map((step) => step.id);
    expect(new Set(ids).size).toBe(4);
    for (const id of ids) {
      expect(id.length).toBeLessThanOrEqual(128);
      expect(SCHEMA_ID_PATTERN.test(id)).toBe(true);
    }

    // Also verify trailing separator stripping when truncation lands on a separator
    const sepDoc = buildWorkflowTierDocument(WORKFLOW_TIER_PRESETS[0]);
    const sepSteps = (sepDoc.body as { steps: Record<string, unknown>[] }).steps;
    if (sepSteps[0]) sepSteps[0].id = `${"b".repeat(121)}.suffix`;
    const sepCopy = duplicateWorkflowStepAtPath(sepDoc, "/body/steps/0");
    expect(sepCopy).not.toBeNull();
    const sepCopiedId = (sepCopy?.document.body as { steps: { id: string }[] }).steps[1]?.id ?? "";
    expect(sepCopiedId).toBe(`${"b".repeat(121)}_copie`);
    expect(sepCopiedId.length).toBeLessThanOrEqual(128);
    expect(SCHEMA_ID_PATTERN.test(sepCopiedId)).toBe(true);
  });

  it("FIAB-616: reports local editor loading instead of claiming validation submission when imported draft creation is rejected", async () => {
    let createCalls = 0;
    const { transport, state } = createDraftFixture({
      createDraftOverride: (input) => {
        createCalls += 1;
        if (createCalls === 1) {
          const source = input.payload.source as { text?: string } | undefined;
          state.id = input.aggregate_id;
          state.revision = 1;
          state.source = source?.text ?? "";
          return okReceipt(input, 1, `workflow-draft:${state.id}`, "completed");
        }
        return okReceipt(input, 0, undefined, "rejected");
      },
    });

    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_A}
        onNavigateRuns={() => {}}
      />,
    );

    await waitForWorkflowControl("tier-preset-load-tier-1-debutant");
    fireEvent.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));
    await waitFor(() => {
      expect(createCalls).toBe(1);
    });

    await waitForWorkflowControl("workflow-import-json-toggle");
    fireEvent.click(screen.getByTestId("workflow-import-json-toggle"));
    const nextJson = JSON.stringify({
      ...(JSON.parse(state.source) as Record<string, unknown>),
      workflow_id: "wf.fichier.refuse",
    });
    fireEvent.change(screen.getByTestId("workflow-import-textarea"), {
      target: { value: nextJson },
    });
    fireEvent.click(screen.getByTestId("workflow-import-submit"));

    await waitFor(() => {
      expect(createCalls).toBe(2);
    });

    expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(0);
    const notice = screen.getByTestId("workflow-workbench-notice").textContent;
    expect(notice).not.toContain("soumis à validation");
    expect(notice).toBe("JSON chargé dans l’éditeur. Consultez le résultat de la commande.");
  });

  it("FIAB-618: displays declared steps across mutually exclusive choice branches with neutral separators instead of a critical path arrow chain", () => {
    const tier2Preset = WORKFLOW_TIER_PRESETS[1];
    if (!tier2Preset) throw new Error("Missing tier 2 preset");
    const definition = buildWorkflowTierDocument(tier2Preset);

    render(
      <WorkflowScaleWorkbench
        definition={definition}
        sourceText={JSON.stringify(definition)}
        validationStatusLabel="Validé"
        dryRunVisible
        dryRunReport={{
          status: "valid",
          validationReportId: REPORT_ID,
          normalizedDigest: DIGEST,
          diagnostics: [],
        }}
        onUpdateDocument={() => {}}
        onCloneWorkflow={() => {}}
        onDryRun={() => {}}
        onImportWorkflowJson={() => {}}
      />,
    );

    expect(screen.queryByText("Chemin critique estimé")).toBeNull();
    const heading = screen.getByText("Étapes déclarées (tous chemins)");
    const valueText = heading.nextElementSibling?.textContent ?? "";
    expect(valueText).toContain(" · ");
    expect(valueText).not.toContain("→");
  });

  it("FIAB-619: strips trailing dots after 32-char truncation when deriving workflow_id in WorkflowCreationWizard", async () => {
    const { transport, state } = createDraftFixture();
    render(
      <WorkflowCreationWizard
        transport={transport}
        onCreated={() => {}}
        onClose={() => {}}
        isOpen
        initialProjectId={PROJECT_A}
      />,
    );

    fireEvent.click(screen.getByTestId("workflow-template-report-synthesis"));
    fireEvent.click(screen.getByTestId("workflow-wizard-next"));

    const title = "Validation des factures clients et synthèse";
    expect(title.slice(0, 32).at(-1)).toBe(" ");
    fireEvent.change(screen.getByLabelText("Nom du workflow"), { target: { value: title } });
    fireEvent.click(screen.getByTestId("workflow-wizard-save"));

    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
    });
    const generatedId = (JSON.parse(state.source) as { workflow_id: string }).workflow_id;
    expect(generatedId).toBe("wf.validation.des.factures.clients");
    expect(SCHEMA_ID_PATTERN.test(generatedId)).toBe(true);
  });
});
