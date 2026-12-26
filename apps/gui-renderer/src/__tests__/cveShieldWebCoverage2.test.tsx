// SPDX-License-Identifier: Apache-2.0
/**
 * Targeted Web branch-coverage tests #2 for CVE-Shield (M296 / Mandate 303 §C).
 * Covers `connectedProjections.ts` (all decoders, edge cases, hostile/malformed
 * payloads, diff hunks, reports, terminals) and `ProviderSetupWizard.tsx`
 * (family filters, presets, HTTPS/mTLS/max_inflight/forbidden-header validation,
 * local_only_enforced, web-mode secret guard, save & dismiss cleanup).
 */
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ProviderSetupWizard } from "../components/wizards/ProviderSetupWizard";
import {
  decodeActivitySnapshot,
  decodeAgentTreeNodes,
  decodeConnectedGoals,
  decodeConnectedMissions,
  decodeDaemonOverview,
  decodeProcessTerminals,
  decodeReportSummaryList,
  decodeSearchEventsPage,
  decodeWorkspaceDiffDocument,
  decodeWorkspaceDiffOutcome,
  eventEnvelopeToTimelineItem,
  reportSnapshotToMarkdownAst,
  reportSummaryToMarkdownAst,
  resolveMissionDisplayHeading,
} from "../ipc/connectedProjections";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import { FixtureTransport } from "../test/fixtureTransport";

const STREAM_ID = "00000000-0000-4000-8000-00000000a001";

function okReceipt(newRevision = 1) {
  return {
    receipt_id: "00000000-0000-4000-8000-00000000r101",
    command_id: "00000000-0000-4000-8000-00000000c101",
    accepted_at: "2026-12-26T00:00:00Z",
    aggregate_id: "00000000-0000-4000-8000-00000000a101",
    new_revision: newRevision,
    operation_id: null,
    state: "completed" as const,
    event_cursor: { stream_id: STREAM_ID, sequence: newRevision },
    result_ref: null,
  };
}

describe("CVE-Shield Web coverage #2 — connectedProjections decoders & edge branches", () => {
  it("decodes DaemonOverview across cost formats, pending_tasks, alerts, drafts, and rejects non-objects", () => {
    expect(() => decodeDaemonOverview(null)).toThrow(/Projection IPC illisible/);
    expect(() => decodeDaemonOverview([])).toThrow(/Projection IPC illisible/);

    const ov = decodeDaemonOverview({
      mode: "ready",
      effective_isolation_mode: "strict",
      projects: [{ id: "p1" }],
      pending_tasks: [{ task_id: "t1", title: "Run", state: "queued", mission_id: "m1" }],
      alerts: [{ alert_id: "a1", severity: "danger", message: "Disk full", blocking: true }],
      guided_setup_drafts: [
        null,
        { name: "missing-id" },
        { draft_id: "d1", name: "Draft 1", project_id: "p1", template_version_id: "v1" },
      ],
      cost_summary: "$1.25",
      cost: {
        estimatedUsd: "$1.00",
        committed_usd: null,
        confirmedUsd: "$1.25",
        hasUnknownUsage: true,
      },
    });
    expect(ov.projectsCount).toBe(1);
    expect(ov.pendingTasks).toHaveLength(1);
    expect(ov.alerts[0]?.blocking).toBe(true);
    expect(ov.guidedSetupDrafts).toHaveLength(1);
    expect(ov.cost?.committedUsd).toBe("inconnu");
    expect(ov.cost?.hasUnknownUsage).toBe(true);

    // Empty cost block returns null cost
    const bare = decodeDaemonOverview({ cost: {} });
    expect(bare.cost).toBeNull();
  });

  it("decodes missions, goals, display headings, and agent trees with cycles and levels", () => {
    expect(() => decodeConnectedMissions({ wrong: true })).toThrow(/Liste IPC illisible/);

    const missions = decodeConnectedMissions([
      { mission_id: "00000000-0000-4000-8000-000000000555", title: "", goal_id: "g1" },
      { mission_id: "m-named", title: "Audit Sécurité" },
      { title: "skip-no-id" },
    ]);
    expect(missions).toHaveLength(2);

    const goals = decodeConnectedGoals({
      goals: [{ goal_id: "g1", title: "Objectif Qualité" }, { title: "skip-no-goal-id" }],
    });
    expect(goals).toHaveLength(1);

    const m0 = missions[0];
    const m1 = missions[1];
    expect(m0 && resolveMissionDisplayHeading(m0, "Unleash", goals)).toEqual({
      displayTitle: "Objectif Qualité",
      isUuidTitle: true,
    });
    expect(m0 && resolveMissionDisplayHeading(m0, "Unleash", [])).toEqual({
      displayTitle: "Mission active — Unleash",
      isUuidTitle: true,
    });
    expect(m0 && resolveMissionDisplayHeading(m0, null, [])).toEqual({
      displayTitle: "Mission active",
      isUuidTitle: true,
    });
    expect(m1 && resolveMissionDisplayHeading(m1, "Unleash", goals)).toEqual({
      displayTitle: "Audit Sécurité",
      isUuidTitle: false,
    });

    // Agent tree with N+2/N+1/N levels, unknown states, and cyclic parent protection
    const agents = decodeAgentTreeNodes({
      agents: [
        { agent_id: "a-root", level: "n_plus2", state: "active", invocation_state: "running" },
        {
          agent_id: "a-mid",
          organization_parent_id: "a-root",
          level: "N+1",
          state: "unknown_state",
          invocation_state: "bogus",
        },
        { agent_id: "a-cyc1", parentId: "a-cyc2", level: "n", state: "paused" },
        { agent_id: "a-cyc2", parentId: "a-cyc1", level: "N", state: "retired" },
        { name: "skip-missing-id" },
      ],
    });
    expect(agents).toHaveLength(4);
    expect(agents[0]?.hasChildren).toBe(true);
    expect(agents[1]?.depth).toBe(1);
    expect(agents[1]?.logicalState).toBe("dormant");
    expect(agents[1]?.invocationState).toBe("none");
  });

  it("decodes timeline events, activity snapshots, search pages, diffs, reports, and terminals", () => {
    expect(eventEnvelopeToTimelineItem(null)).toBeNull();
    expect(eventEnvelopeToTimelineItem({ envelope: { bad: true } })).toBeNull();
    expect(eventEnvelopeToTimelineItem({ event_id: "e1" })).toBeNull();

    const dangerItem = eventEnvelopeToTimelineItem({
      event_id: "e1",
      event_type: "ActionFailed",
      sequence: 1,
      causation: { kind: "timer", id: "t1" },
      sensitivity: "restricted",
      payload: { reason: "timeout" },
    });
    expect(dangerItem?.severity).toBe("danger");
    expect(dangerItem?.summary).toContain("timeout");

    const attentionItem = eventEnvelopeToTimelineItem({
      envelope: {
        event_id: "e2",
        event_type: "EvidenceStale",
        sequence: 2,
        causation: { kind: "invalid_kind", id: "x" },
        sensitivity: "invalid_sens",
        payload: {},
      },
    });
    expect(attentionItem?.severity).toBe("attention");
    expect(attentionItem?.envelope.causation.kind).toBe("command");
    expect(attentionItem?.envelope.sensitivity).toBe("project");

    const infoItem = eventEnvelopeToTimelineItem({
      envelope: { event_id: "e3", event_type: "RunStarted", sequence: 3, payload: { title: "Go" } },
      severity: "info",
      summary: "Custom summary",
    });
    expect(infoItem?.summary).toBe("Custom summary");

    const snap = decodeActivitySnapshot({
      stream_id: STREAM_ID,
      sequence: 5,
      active_runs: 2,
      active_terminals: 1,
      unknown_outcome_actions: 0,
      recent_events: [{ event_id: "e4", event_type: "StepDone", sequence: 4 }, { invalid: true }],
    });
    expect(snap.recentEvents).toHaveLength(1);

    const searchPage = decodeSearchEventsPage({
      items: [{ event_id: "e5", event_type: "RunCompleted", sequence: 5 }, null],
      next_cursor: "cur-2",
    });
    expect(searchPage.items).toHaveLength(1);
    expect(searchPage.nextCursor).toBe("cur-2");

    // Workspace diffs: empty, lines (+/-/space/header/raw), entries-only fallback, truncated
    const emptyDiff = decodeWorkspaceDiffOutcome({
      base_ref: "head",
      target_ref: "worktree",
      lines: [],
      entries: [],
    });
    expect(emptyDiff.kind).toBe("empty");
    expect(decodeWorkspaceDiffDocument({ base_ref: "main", target_ref: "dev" })).toBeNull();

    const richDiff = decodeWorkspaceDiffOutcome(
      {
        base_ref: "HEAD",
        target_ref: "feat",
        truncated: true,
        entries: [
          null,
          {
            path: "src/app.ts",
            hunks: ["@@ -1 +1 @@", "--- a", "+++ b", "-old", "+new", " ctx", "raw"],
          },
        ],
      },
      "Unleash",
    );
    expect(richDiff.kind).toBe("diff");
    if (richDiff.kind === "diff") {
      expect(richDiff.diff.title).toContain("tronqué");
      expect(richDiff.diff.path).toBe("src/app.ts");
    }

    const entriesOnly = decodeWorkspaceDiffDocument({
      entries: [{ path: "README.md", change_kind: "added" }],
    });
    expect(entriesOnly?.modifiedText).toContain("added: README.md");

    // Reports & Markdown ASTs
    const summaries = decodeReportSummaryList({
      reports: [
        { report_id: "r1", title: "Audit", verdict: "pass", cost_summary: "$0.02" },
        { report_id: "r2" },
        { title: "skip-no-id" },
      ],
    });
    expect(summaries).toHaveLength(2);
    const r0 = summaries[0];
    const r1 = summaries[1];
    expect(r0 && reportSummaryToMarkdownAst(r0).blocks.length).toBe(3);
    expect(r1 && reportSummaryToMarkdownAst(r1).blocks.length).toBe(2);

    const snapAst = reportSnapshotToMarkdownAst({
      title: "Rapport M296",
      status: "ok",
      scope: "project",
      rows: [
        null,
        { key: "CVE", verdict: "pass", evidence_ref: "EV-1" },
        { key: "Sec", verdict: "pass" },
      ],
      missing_sources: ["old-run"],
    });
    expect(snapAst.blocks.some((b) => b.kind === "list")).toBe(true);
    expect(snapAst.blocks.some((b) => b.kind === "blockquote")).toBe(true);

    // Terminals
    const procs = decodeProcessTerminals({
      processes: [
        { process_run_uuid: "p1", lease_id: "l1", cwd_canonical: "/tmp", resource_fence: 3 },
      ],
    });
    expect(procs[0]?.attached).toBe(true);
    expect(procs[0]?.fence).toBe(3);
  });
});

describe("CVE-Shield Web coverage #2 — ProviderSetupWizard validation & flows", () => {
  const defaultRuntime: RuntimeContextValue = {
    runtimeMode: "web",
    remoteSession: null,
    persistentWorkspace: null,
    dataWorkspaceScope: null,
    scribePublicUrl: null,
    allowLocalApiKeys: false,
    hasNativeSecretChannel: false,
    hasAifmConfigured: false,
    localOnlyEnforced: false,
    openrouterFreeOnly: true,
    sseConnected: true,
    openProviderWizard: () => {},
    openProviderSettings: () => {},
    openWorkflowWizard: () => {},
    openQuickModelSwitch: () => {},
    openSecurityGuard: () => {},
    openDiffWorkspace: () => {},
    openTerminalActivity: () => {},
  };

  it("filters families, selects presets, validates invalid URLs/HTTPS/maxInflight/mTLS/forbidden headers, and saves local profile", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    const onSaved = vi.fn();
    const transport = new FixtureTransport({
      commands: {
        SetProviderProfile: okReceipt(1),
        SetPolicy: okReceipt(2),
        RevokeSubject: okReceipt(3),
      },
    });

    // Closed wizard renders nothing
    const { rerender } = render(
      <RuntimeContext.Provider value={defaultRuntime}>
        <ProviderSetupWizard
          isOpen={false}
          onClose={onClose}
          transport={transport}
          scope={null}
          onSaved={onSaved}
        />
      </RuntimeContext.Provider>,
    );
    expect(screen.queryByTestId("provider-wizard-modal")).not.toBeInTheDocument();

    // Open in step 1: test family filter tabs + selecting self-hosted vLLM preset
    rerender(
      <RuntimeContext.Provider value={defaultRuntime}>
        <ProviderSetupWizard
          isOpen
          onClose={onClose}
          transport={transport}
          scope={null}
          onSaved={onSaved}
        />
      </RuntimeContext.Provider>,
    );
    await user.click(screen.getByRole("button", { name: "Auto-hébergé privé" }));
    await user.click(screen.getByTestId("provider-preset-vllm"));
    await user.click(screen.getByTestId("provider-wizard-next"));
    expect(screen.getByTestId("provider-wizard-step-2")).toBeInTheDocument();

    // Open advanced options and test forbidden header + partial mTLS + non-HTTPS errors
    await user.click(screen.getByText(/Options avancées/i));
    const endpointInput = screen.getByTestId("provider-wizard-endpoint");
    await user.clear(endpointInput);
    await user.type(endpointInput, "http://remote-plain.example:8000");

    // Advance to step 3 and attempt save -> rejected for non-HTTPS on self_hosted_private
    await user.click(screen.getByTestId("provider-wizard-next"));
    await user.click(screen.getByTestId("provider-wizard-save"));
    expect(await screen.findByText(/exigent une adresse chiffrée en HTTPS/i)).toBeInTheDocument();

    // Go back to step 2 -> set valid HTTPS, partial mTLS (cert without key)
    await user.click(screen.getByTestId("provider-wizard-back"));
    await user.clear(screen.getByTestId("provider-wizard-endpoint"));
    await user.type(
      screen.getByTestId("provider-wizard-endpoint"),
      "https://vllm.corp.internal:8443",
    );
    await user.type(screen.getByLabelText(/Certificat client/i), "/etc/ssl/client.pem");
    await user.click(screen.getByTestId("provider-wizard-next"));
    await user.click(screen.getByTestId("provider-wizard-save"));
    expect(await screen.findByText(/certificat client et sa clé privée/i)).toBeInTheDocument();

    // Go back -> add key + forbidden Authorization header
    await user.click(screen.getByTestId("provider-wizard-back"));
    await user.type(screen.getByLabelText(/Clé privée client/i), "/etc/ssl/client.key");
    const headersArea = screen.getByLabelText(/En-têtes HTTP personnalisés/i);
    await user.type(headersArea, "Authorization: Bearer leak");
    await user.click(screen.getByTestId("provider-wizard-next"));
    await user.click(screen.getByTestId("provider-wizard-save"));
    expect(await screen.findByText(/En-tête refusé/i)).toBeInTheDocument();

    // Go back -> test invalid max_inflight (99)
    await user.click(screen.getByTestId("provider-wizard-back"));
    await user.clear(screen.getByLabelText(/En-têtes HTTP personnalisés/i));
    await user.type(screen.getByLabelText(/En-têtes HTTP personnalisés/i), "X-Title: UnleashCI");
    const inflightInput = screen.getByLabelText(/Exécutions simultanées/i);
    await user.clear(inflightInput);
    await user.type(inflightInput, "99");
    await user.click(screen.getByTestId("provider-wizard-next"));
    await user.click(screen.getByTestId("provider-wizard-save"));
    expect(await screen.findByText(/entier entre 1 et 50/i)).toBeInTheDocument();

    // Go back -> fix max_inflight to 4 -> save succeeds!
    await user.click(screen.getByTestId("provider-wizard-back"));
    await user.clear(screen.getByLabelText(/Exécutions simultanées/i));
    await user.type(screen.getByLabelText(/Exécutions simultanées/i), "4");
    await user.click(screen.getByTestId("provider-wizard-next"));
    await user.click(screen.getByTestId("provider-wizard-save"));

    await waitFor(() => {
      expect(onSaved).toHaveBeenCalledTimes(1);
    });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(transport.commands("SetProviderProfile")).toHaveLength(1);
  });

  it("enforces localOnlyEnforced hiding cloud tab and rejects cloud secrets in web mode", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({});

    const { rerender } = render(
      <RuntimeContext.Provider value={{ ...defaultRuntime, localOnlyEnforced: true }}>
        <ProviderSetupWizard
          isOpen
          onClose={vi.fn()}
          transport={transport}
          scope={null}
          onSaved={vi.fn()}
        />
      </RuntimeContext.Provider>,
    );
    expect(screen.queryByRole("button", { name: "Cloud chiffré" })).not.toBeInTheDocument();

    // Cloud draft in web mode without completeNativeSecretImport shows secure web note & refuses save
    rerender(
      <RuntimeContext.Provider value={defaultRuntime}>
        <ProviderSetupWizard
          isOpen
          onClose={vi.fn()}
          transport={transport}
          scope={null}
          onSaved={vi.fn()}
          initialDraft={{
            providerKind: "openai",
            endpoint: "https://api.openai.com/v1",
            model: "gpt-6-luna",
            placementClass: "external_cloud",
            nameHint: "OpenAI Copy",
          }}
        />
      </RuntimeContext.Provider>,
    );
    await user.click(screen.getByTestId("provider-preset-openai"));
    await user.click(screen.getByTestId("provider-wizard-next"));
    expect(screen.getByText(/Mode Web sécurisé actif/i)).toBeInTheDocument();
    await user.click(screen.getByTestId("provider-wizard-next"));
    await user.click(screen.getByTestId("provider-wizard-save"));
    expect(await screen.findByText(/provisionnées côté hôte/i)).toBeInTheDocument();
  });
});
