// SPDX-License-Identifier: Apache-2.0
// Mandate M213 (Astra 185-R3) — Core GUI renderer regression tests (22 findings:
// FIAB-770, 771, 772, 899..909, 911..913, 917..920, 923).
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { TimelinePanel } from "../components/TimelinePanel";
import { WorkflowRunCreateForm } from "../components/WorkflowRunCreateForm";
import { WorkflowRunViewer } from "../components/WorkflowRunPanel";
import { BudgetAllocationChart } from "../components/charts/BudgetAllocationChart";
import { ModelCostComparisonChart } from "../components/charts/ModelCostComparisonChart";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import { buildRunObservationGraph } from "../components/workflows/workflowGraphModel";
import { NavigationTargetContext, type NavigationTarget } from "../ipc/navigationTarget";
import type { ProviderProfileRow } from "../ipc/providerProfileViews";
import type { CommandReceipt, EventEnvelope, GuiCommandInput, QueryResponse } from "../ipc/types";
import { usdToMicros } from "../ipc/usdAmount";
import { MissionsSpace } from "../spaces/MissionsSpace";
import { ReportsSpace } from "../spaces/ReportsSpace";
import { ChatProvenance } from "../spaces/chat/ChatTurnStatus";
import type { AssistantTurn } from "../spaces/chat/chatViews";
import { BudgetSettings } from "../spaces/settings/BudgetSettings";
import { FixtureTransport } from "../test/fixtureTransport";

function makeId(n: number): string {
  return `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
}

const PROJECT_A = makeId(1);
const STREAM_B = makeId(2);
const MISSION_M = makeId(3);
const RUN_R = makeId(4);
const STREAM_S = makeId(5);
const VERSION_V = makeId(6);
const TARGET_T = makeId(7);
const DIGEST = `sha256:${"a".repeat(64)}`;

function reply(result: unknown): QueryResponse {
  return { request_id: makeId(50), watermark: null, result };
}

function okReceipt(
  request: GuiCommandInput,
  overrides: Partial<CommandReceipt> = {},
): CommandReceipt {
  return {
    receipt_id: makeId(59),
    command_id: request.command_id,
    aggregate_id: request.aggregate_id,
    state: "completed",
    new_revision: request.expected_revision + 1,
    operation_id: null,
    event_cursor: { stream_id: STREAM_S, sequence: 1 },
    accepted_at: "2026-12-11T09:00:00Z",
    ...overrides,
  };
}

function makeEvent(sequence: number, payload: Record<string, unknown> = {}): EventEnvelope {
  return {
    event_id: makeId(100 + sequence),
    stream_id: STREAM_S,
    sequence,
    event_type: "RunCreated",
    schema_version: 1,
    occurred_at: "2026-12-05T05:00:00Z",
    recorded_at: "2026-12-05T05:00:00Z",
    project_id: PROJECT_A,
    aggregate_id: TARGET_T,
    aggregate_revision: 1,
    actor_ref: "daemon",
    correlation_id: PROJECT_A,
    command_id: PROJECT_A,
    causation: { kind: "command", id: PROJECT_A },
    payload_hash: DIGEST,
    payload,
    sensitivity: "project",
  };
}

function makeRun(overrides: Record<string, unknown> = {}) {
  return {
    project_id: PROJECT_A,
    run_id: RUN_R,
    state: "running",
    purpose: "operational",
    mission_id: MISSION_M,
    revision: 1,
    workflow_version_id: VERSION_V,
    definition_hash: DIGEST,
    effective_bundle_hash: DIGEST,
    ...overrides,
  };
}

const PROJECTS_REPLY = reply([{ project_id: PROJECT_A, name: "Atlas", revision: 1 }]);

function makeMission(missionId: string, title: string, state = "active") {
  return {
    mission_id: missionId,
    project_id: PROJECT_A,
    title,
    state,
    revision: 1,
    owner_kind: "user",
  };
}

function runPrepQueries() {
  return {
    ListWorkflows: reply({
      items: [
        {
          workflow_id: "revue.projet",
          workflow_version_id: VERSION_V,
          version: 1,
          digest: DIGEST,
          status: "published",
        },
      ],
    }),
    ListMissions: reply({ items: [makeMission(MISSION_M, "Livrables")] }),
    SearchEvents: reply({
      items: [
        {
          event_type: "MissionAssigned",
          aggregate_id: MISSION_M,
          aggregate_revision: 1,
          project_id: PROJECT_A,
          payload: { scope_ref: DIGEST },
        },
      ],
    }),
  };
}

function makeReportRow(reportId: string, title: string) {
  return {
    report_id: reportId,
    title,
    scope: "project",
    status: "complete",
    format: "json",
    revision: 1,
    created_at_ms: 1796423798535,
  };
}

function makeReportSnapshot(reportId: string, title: string, totalRuns: number) {
  return {
    ...makeReportRow(reportId, title),
    project_id: PROJECT_A,
    subject_kind: "project",
    subject_id: PROJECT_A,
    as_of_sequence: 42,
    sections: { outcome: { status: "complete", runs: { total: totalRuns } } },
    rows: [],
    missing_sources: [],
    content_hash: DIGEST,
  };
}

function normalizeSpaces(value: string): string {
  return value.replace(/\s+/gu, " ").trim();
}

function makeAssistantTurn(overrides: Partial<AssistantTurn> = {}): AssistantTurn {
  return {
    id: makeId(201),
    messageId: makeId(202),
    responseMessageId: makeId(203),
    invocationId: makeId(204),
    attemptId: makeId(205),
    state: "completed",
    reason: null,
    profileId: "profile-local",
    profileVersion: 1,
    model: "Analyse",
    dataLocality: "local_only",
    observedLocality: "local",
    latencyMs: null,
    inputTokens: null,
    outputTokens: null,
    ...overrides,
  };
}

function makeProfileRow(overrides: Partial<ProviderProfileRow> = {}): ProviderProfileRow {
  return {
    id: makeId(70),
    version: 1,
    reference: "profile-ref",
    model: "modèle-local-0",
    provider: "ollama",
    dataLocality: "local_only",
    placementClass: "local_loopback",
    tls: null,
    maxInflight: null,
    extraHeaders: {},
    declaredCapabilities: [],
    qualification: "qualified",
    subjectStatus: null,
    ...overrides,
  };
}

async function clickNode(target: string | Element): Promise<void> {
  await act(async () => {
    const element = typeof target === "string" ? screen.getByText(target) : target;
    fireEvent.click(element);
    await Promise.resolve();
  });
}

afterEach(() => {
  cleanup();
});

describe("Mandat M213 (Astra 185-R3) — Correctifs GUI cœur", () => {
  it("FIAB-770: BudgetAllocationChart affiche 0,00 $US pour un plafond global saisi à zéro (0 et 0,00) et conserve la référence 10 $US pour vide ou négatif", () => {
    const cases: ReadonlyArray<readonly [string, number]> = [
      ["", 10],
      ["10,50", 10.5],
      ["0", 0],
      ["0,00", 0],
      ["-2", 10],
    ];

    for (const [text, expected] of cases) {
      cleanup();
      const micros = usdToMicros(text);
      const previewLimitUsd = micros === null ? null : micros / 1_000_000;
      render(<BudgetAllocationChart previewLimitUsd={previewLimitUsd} modelPolicyCount={2} />);
      const figure = screen.getByTestId("budget-allocation-chart");
      const metric = figure.querySelector("strong.ui-chart-metric-value")?.textContent ?? "";
      const aria = figure.getAttribute("aria-label") ?? "";
      expect(aria.endsWith(metric)).toBe(true);
      const numeric = Number(normalizeSpaces(metric).split(" ")[0]?.replace(",", ".") ?? "NaN");
      expect(numeric).toBe(expected);
      if (text === "0" || text === "0,00") {
        expect(figure.textContent).toContain("Aperçu des paliers du plafond saisi");
        expect(aria).not.toContain("10,00");
      }
    }
  });

  it("FIAB-771: ChatProvenance conserve les millisecondes pour les latences de 1 à 999 ms et les secondes pour 0 et >= 1000 ms", () => {
    const cases: ReadonlyArray<readonly [number, string]> = [
      [0, "0 s"],
      [1, "1 ms"],
      [25, "25 ms"],
      [49, "49 ms"],
      [1000, "1 s"],
      [1200, "1,2 s"],
    ];

    for (const [latencyMs, expected] of cases) {
      cleanup();
      const { container } = render(
        <ChatProvenance turn={makeAssistantTurn({ latencyMs, outputTokens: null })} />,
      );
      const spans = Array.from(container.querySelectorAll(".chat-provenance > span")).map((node) =>
        normalizeSpaces(node.textContent),
      );
      expect(spans.at(-1)).toBe(expected);
    }
  });

  it("FIAB-772: ChatProvenance accorde le compteur de jetons en sortie au singulier pour 0 et 1 et au pluriel à partir de 2", () => {
    const cases: ReadonlyArray<readonly [number, string]> = [
      [0, "0 jeton en sortie"],
      [1, "1 jeton en sortie"],
      [2, "2 jetons en sortie"],
      [1000, "1 000 jetons en sortie"],
    ];

    for (const [outputTokens, expected] of cases) {
      cleanup();
      const { container } = render(
        <ChatProvenance turn={makeAssistantTurn({ latencyMs: null, outputTokens })} />,
      );
      const spans = Array.from(container.querySelectorAll(".chat-provenance > span")).map((node) =>
        normalizeSpaces(node.textContent),
      );
      expect(spans.at(-1)).toBe(expected);
    }
  });

  it("FIAB-899: BudgetSettings et BudgetAllocationChart affichent 0,00 $US à la saisie de 0, gèrent vide/12,50 et rejettent -1", async () => {
    const pool = {
      max_active_executions: 5,
      control_reserve_mode: "soft",
      control_reserved_units: 1,
      control_burst_limit: 1,
      checkpoint_escalation_s: 30,
      project_weight: 1,
    };
    const bus = new FixtureTransport({
      queries: {
        GetDaemonStatus: reply({ authority_generation: VERSION_V }),
        ReadSettings: reply({ revision: 2, execution_pool: pool }),
        ListProviderProfiles: reply({ profiles: [] }),
      },
      commands: { SetSettings: (req) => okReceipt(req) },
    });

    await act(async () => {
      render(<BudgetSettings transport={bus} />);
      await Promise.resolve();
    });

    const field = screen.getByLabelText("Nouveau plafond en USD");
    const figure = screen.getByTestId("budget-allocation-chart");
    const readMetric = () => figure.querySelector("strong")?.textContent ?? "";

    expect(readMetric()).toMatch(/10,00/);

    fireEvent.change(field, { target: { value: "12,50" } });
    expect(readMetric()).toMatch(/12,50/);

    fireEvent.change(field, { target: { value: "-1" } });
    const saveButton = screen.getByRole("button", { name: "Enregistrer le budget" });
    expect(saveButton).toBeDisabled();
    expect(readMetric()).toMatch(/10,00/);

    fireEvent.change(field, { target: { value: "0" } });
    const shown = readMetric();
    const label = figure.getAttribute("aria-label") ?? "";
    expect(figure.textContent).toContain("Aperçu des paliers du plafond saisi");

    await clickNode("Enregistrer le budget");
    const patch = bus.commands("SetSettings")[0]?.request.payload.patch as
      { budget_account?: { limit_micros?: number } } | undefined;
    expect(patch?.budget_account?.limit_micros).toBe(0);
    expect(shown).toMatch(/^0,00/);
    expect(label).not.toContain("10,00");
  });

  it("FIAB-900: WorkflowRunPreparationFields conserve les données JSON d’entrée en passant au mode avancé et signale un JSON invalide", async () => {
    const bus = new FixtureTransport({
      queries: runPrepQueries(),
      commands: { CreateRun: (req) => okReceipt(req, { state: "rejected" }) },
    });
    const user = userEvent.setup();

    await act(async () => {
      render(
        <WorkflowRunCreateForm
          projectId={PROJECT_A}
          transport={bus}
          onConsult={() => {}}
          onConfirmed={() => {}}
        />,
      );
      await Promise.resolve();
    });

    await user.click(screen.getByText("Préparer une exécution"));
    await screen.findByText("Périmètre de la mission repris");
    await user.click(screen.getByText("Données d’entrée (facultatif)"));

    const input = screen.getByTestId("workflow-run-inputs-json");
    fireEvent.change(input, { target: { value: "{invalid" } });
    expect(screen.getByRole("button", { name: "Préparer l’exécution" })).toBeDisabled();

    const initial = { items: [{ invoice: "F-41", quantity: 7 }], city: "Québec" };
    fireEvent.change(input, { target: { value: JSON.stringify(initial) } });
    await user.click(screen.getByRole("button", { name: "Préparer l’exécution" }));
    expect(bus.commands("CreateRun")[0]?.request.payload.inputs).toEqual(initial);

    await screen.findByText("Périmètre de la mission repris");
    await clickNode("Mode avancé");

    const workflowInput = document.querySelector<HTMLInputElement>("input[name=workflow]");
    expect(workflowInput?.value).toBe("revue.projet");

    await user.click(screen.getByRole("button", { name: "Préparer le run" }));
    const payloads = bus.commands("CreateRun").map((call) => call.request.payload);
    expect(payloads).toHaveLength(2);
    expect(payloads[1]?.inputs).toEqual(initial);

    const expertTextarea = screen.getByLabelText("Données d’entrée (JSON)");
    fireEvent.change(expertTextarea, { target: { value: "{invalide" } });
    expect(screen.getByText("JSON des données d’entrée invalide.")).toBeVisible();
    expect(screen.getByRole("button", { name: "Préparer le run" })).toBeDisabled();
  });

  it("FIAB-901: MissionsSpace n’emporte pas le motif de révision vers la mission révélée par le filtre actif", async () => {
    const list = [
      makeMission(MISSION_M, "Invoices April", "ready"),
      makeMission(RUN_R, "Invoices May", "active"),
    ];
    const empty = reply({ items: [] });
    const bus = new FixtureTransport({
      queries: {
        ListProjects: PROJECTS_REPLY,
        ListMissions: reply({ items: list }),
        ListAgents: empty,
        ListAlerts: empty,
        ListDecisions: empty,
        GetActivitySnapshot: reply({ recent_events: [] }),
      },
      commands: { ReviseMission: (req) => okReceipt(req) },
    });

    await act(async () => {
      render(<MissionsSpace transport={bus} />);
      await Promise.resolve();
    });

    await clickNode("Examiner une décision");
    const input = screen.getByLabelText<HTMLInputElement>("Motif de la décision");
    const button = screen.getByRole("button", { name: "Proposer une révision" });
    expect(button).toBeDisabled();
    expect(screen.getByText(/Décisions · Invoices April/)).toBeVisible();

    fireEvent.change(input, { target: { value: "Retirer la facture d’avril 17" } });
    expect(button).toBeEnabled();

    await clickNode(screen.getByLabelText("Missions actives uniquement"));
    expect(screen.getByText(/Décisions · Invoices May/)).toBeVisible();
    expect(input.value).toBe("");

    await clickNode(button);
    expect(bus.commands("ReviseMission")).toHaveLength(0);

    fireEvent.change(input, { target: { value: "Vérifier mai" } });
    await clickNode(button);
    expect(bus.commands("ReviseMission")[0]?.request.aggregate_id).toBe(RUN_R);
  });

  it("FIAB-902: WorkflowRunPanel affiche dans l’inspecteur le nombre réel d’étapes suivies sans boucle for_each", async () => {
    const steps = [
      { step_id: makeId(31), definition_node_id: "prepare", state: "succeeded" },
      { step_id: makeId(32), definition_node_id: "sort", state: "running" },
    ];
    const bus = new FixtureTransport({
      queries: { GetRun: reply(makeRun({ steps, for_each_cursors: [] })) },
    });

    await act(async () => {
      render(<WorkflowRunViewer projectId={PROJECT_A} runId={RUN_R} transport={bus} />);
      await Promise.resolve();
    });

    const liveCount = screen.getByTestId("workflow-live-steps-strip").children.length;
    expect(liveCount).toBe(2);

    await clickNode(screen.getByTestId("structured-detail-open-run"));
    const label = screen.getByText("Étapes suivies");
    expect(label.nextElementSibling?.textContent).toBe(String(liveCount));
  });

  it("FIAB-903: WorkflowRunPanel libelle mismatch_count en écarts de colonnes ou de montants et duplicate_count en groupes de clés en doublon", async () => {
    const summary = {
      left_row_count: 1,
      right_row_count: 1,
      matched_count: 0,
      missing_left_count: 0,
      missing_right_count: 0,
      mismatch_count: 2,
      duplicate_count: 1,
      amount_totals: [
        { column: "minor", left_total_minor: 700, right_total_minor: 800, delta_minor: -100 },
      ],
    };
    const action = {
      action_id: makeId(81),
      definition_node_id: "compare",
      state: "observed_success",
      outputs: { report_complete: true, all_matched: false, mutation_count: 0, summary },
    };
    const bus = new FixtureTransport({
      queries: { GetRun: reply(makeRun({ state: "succeeded", replay_actions: [action] })) },
    });

    await act(async () => {
      render(<WorkflowRunViewer projectId={PROJECT_A} runId={RUN_R} transport={bus} />);
      await Promise.resolve();
    });

    const panel = screen.getByTestId("csv-run-report");
    const deltaTerm = Array.from(panel.querySelectorAll("dt")).find(
      (dt) => dt.nextElementSibling?.textContent === "2",
    );
    expect(deltaTerm).toBeDefined();
    expect(within(panel).getByText("Lignes à gauche").nextElementSibling?.textContent).toBe("1");
    expect(within(panel).getByText("Écart observé").nextElementSibling?.textContent).toBe("-100");
    expect(deltaTerm?.textContent.toLowerCase() ?? "").not.toContain("lignes");
    expect(deltaTerm?.textContent ?? "").toBe("Écarts de colonnes ou de montants");
    expect(
      within(panel).getByText("Groupes de clés en doublon").nextElementSibling?.textContent,
    ).toBe("1");
  });

  it("FIAB-904: TimelinePanel affiche une erreur lors de l’échec de la deuxième page au lieu de réafficher la première page", async () => {
    const bus = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ recent_events: [makeEvent(9)] }),
        SearchEvents: (req) => {
          if (req.payload.opaque_cursor) {
            throw new Error("Page suivante indisponible");
          }
          return reply({ items: [makeEvent(9)], next_cursor: "second" });
        },
      },
      stream: { cursor: { stream_id: STREAM_S, sequence: 9 } },
    });

    await act(async () => {
      render(
        <TimelinePanel
          transport={bus}
          pageSize={1}
          projectId={PROJECT_A}
          onSelectEvent={() => {}}
          selectedEventId={null}
        />,
      );
      await Promise.resolve();
    });

    expect(screen.getByTestId("event-row-9")).toBeInTheDocument();
    await clickNode("Page suivante");

    expect(bus.queries("SearchEvents")[1]?.request.payload.opaque_cursor).toBe("second");
    expect(screen.queryByTestId("timeline-error")).not.toBeNull();
    expect(screen.queryByTestId("event-row-9")).toBeNull();

    await clickNode("Page précédente");
    expect(screen.getByTestId("event-row-9")).toBeInTheDocument();
  });

  it("FIAB-905: TimelinePanel conserve l’ordre décroissant de séquence lors de la réception d’un lot d’événements en direct", async () => {
    const bus = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ recent_events: [makeEvent(2), makeEvent(1)] }),
        SearchEvents: reply({ items: [makeEvent(2), makeEvent(1)] }),
      },
      stream: { cursor: { stream_id: STREAM_S, sequence: 2 } },
    });

    await act(async () => {
      render(
        <TimelinePanel
          transport={bus}
          pageSize={6}
          projectId={PROJECT_A}
          onSelectEvent={() => {}}
          selectedEventId={null}
        />,
      );
      await Promise.resolve();
    });

    const readRows = () =>
      Array.from(document.querySelectorAll("[data-testid^=event-row-]")).map((el) =>
        Number((el.getAttribute("data-testid") ?? "").slice("event-row-".length)),
      );

    expect(readRows()).toEqual([2, 1]);

    await act(async () => {
      bus.pushNotification({
        kind: "events",
        events: [makeEvent(3), makeEvent(4), makeEvent(5)],
        cursor: { stream_id: STREAM_S, sequence: 5 },
      });
      await Promise.resolve();
    });

    expect(readRows()).toEqual([5, 4, 3, 2, 1]);
  });

  it("FIAB-906: TimelinePanel retrouve en direct une référence présente dans le payload imbriqué d’un événement filtré", async () => {
    const sample = makeEvent(19, { order: { external_reference: "INV-724" } });
    const negative = makeEvent(18, { order: { external_reference: "INV-722" } });
    let source: Array<ReturnType<typeof makeEvent>> = [];
    const bus = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ recent_events: [] }),
        SearchEvents: ({ payload }) => {
          const rawQuery = typeof payload.query === "string" ? payload.query.toLowerCase() : "";
          return reply({
            items: source.filter((item) =>
              JSON.stringify(item.payload).toLowerCase().includes(rawQuery),
            ),
          });
        },
      },
      stream: { cursor: { stream_id: STREAM_S, sequence: 17 } },
    });

    await act(async () => {
      render(
        <TimelinePanel
          transport={bus}
          projectId={PROJECT_A}
          onSelectEvent={() => {}}
          selectedEventId={null}
        />,
      );
      await Promise.resolve();
    });

    await act(async () => {
      fireEvent.change(screen.getByTestId("timeline-filter-input"), {
        target: { value: "inv-724" },
      });
      await Promise.resolve();
    });
    expect(bus.queries("SearchEvents").at(-1)?.request.payload.query).toBe("inv-724");
    expect(screen.getByTestId("timeline-empty")).toBeInTheDocument();

    source = [sample, negative];
    await act(async () => {
      bus.pushNotification({
        kind: "events",
        events: [negative, sample],
        cursor: { stream_id: STREAM_S, sequence: 19 },
      });
      await Promise.resolve();
    });

    const liveFound = screen.queryByTestId("event-row-19") !== null;
    expect(screen.queryByTestId("event-row-18")).toBeNull();

    await clickNode("Actualiser");
    const rereadFound = screen.queryByTestId("event-row-19") !== null;
    expect(rereadFound).toBe(true);
    expect(liveFound).toBe(rereadFound);
  });

  it("FIAB-907: TimelinePanel purge les événements locaux lorsqu’un snapshot_loaded change de flux ou demande une resynchronisation", async () => {
    const bus = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ recent_events: [] }),
        SearchEvents: reply({ items: [] }),
      },
      stream: { cursor: { stream_id: STREAM_S, sequence: 1 } },
    });

    await act(async () => {
      render(
        <TimelinePanel
          transport={bus}
          projectId={PROJECT_A}
          onSelectEvent={() => {}}
          selectedEventId={null}
        />,
      );
      await Promise.resolve();
    });

    await act(async () => {
      bus.pushNotification({
        kind: "events",
        events: [makeEvent(2)],
        cursor: { stream_id: STREAM_S, sequence: 2 },
      });
      await Promise.resolve();
    });
    expect(screen.getByTestId("event-row-2")).toBeInTheDocument();

    await act(async () => {
      bus.pushNotification({
        kind: "snapshot_loaded",
        watermark: { stream_id: STREAM_B, sequence: 0 },
        snapshot: { recent_events: [] },
        resync_reason: "stream_changed",
      });
      await Promise.resolve();
    });

    expect(screen.getByText(/Curseur : seq/).textContent).toMatch(/seq 0/);
    expect(screen.queryAllByRole("listitem")).toHaveLength(0);
  });

  it("FIAB-908: WorkflowRunPanel retient la dernière tentative d’une étape et la dernière action de rejeu d’un nœud", async () => {
    // Cas 1 : tentative 1 échouée, tentative 2 réussie sur la même itération
    const makeStep = (attempt: number, state: string) => ({
      step_id: makeId(attempt + 10),
      definition_node_id: "facturation",
      iteration_vector: [1],
      step_attempt: attempt,
      state,
    });
    const retryBus = new FixtureTransport({
      queries: {
        GetRun: ({ payload }) =>
          reply(
            makeRun({
              run_id: payload.run_id,
              state: "succeeded",
              steps:
                payload.run_id === RUN_R
                  ? [makeStep(1, "failed"), makeStep(2, "succeeded")]
                  : [makeStep(1, "succeeded")],
            }),
          ),
      },
    });

    let rerenderRetry: ((ui: React.ReactElement) => void) | null = null;
    await act(async () => {
      const view = render(
        <WorkflowRunViewer projectId={PROJECT_A} runId={TARGET_T} transport={retryBus} />,
      );
      rerenderRetry = view.rerender;
      await Promise.resolve();
    });
    const stripState = () =>
      screen.getByTestId("workflow-live-steps-strip").children[0]?.getAttribute("data-step-state");
    expect(stripState()).toBe("succeeded");

    await act(async () => {
      rerenderRetry?.(
        <WorkflowRunViewer projectId={PROJECT_A} runId={RUN_R} transport={retryBus} />,
      );
      await Promise.resolve();
    });
    expect(stripState()).toBe("succeeded");
    expect(screen.queryByTestId("workflow-active-step-callout")).toBeNull();

    cleanup();

    // Cas 2 : deux actions de rejeu sur le même nœud, succès puis échec
    const makeAction = (n: number, state: string) => ({
      action_id: makeId(n),
      step_id: TARGET_T,
      definition_node_id: "unit_price",
      replay_worker_id: STREAM_S,
      action_type: "demo.data.observe",
      state,
      revision: 2,
    });
    const replayBus = new FixtureTransport({
      queries: {
        GetRun: reply(
          makeRun({
            state: "failed",
            replay_actions: [
              makeAction(81, "observed_success"),
              makeAction(82, "observed_failure"),
            ],
          }),
        ),
      },
    });

    await act(async () => {
      render(<WorkflowRunViewer projectId={PROJECT_A} runId={RUN_R} transport={replayBus} />);
      await Promise.resolve();
    });

    const pill = screen.getByTestId("workflow-live-steps-strip").children[0];
    expect(pill?.getAttribute("data-step-state")).toBe("failed");
    expect(screen.getByTestId("workflow-run-progress-bar").getAttribute("aria-valuenow")).toBe("0");
  });

  it("FIAB-909: buildRunObservationGraph distingue deux boucles distinctes d’une même étape et ouvre le détail de chacune", async () => {
    const makeCursor = (loopId: string, itemCount: number, nextIndex: number) => ({
      step_id: TARGET_T,
      loop_id: loopId,
      phase: "body",
      item_count: itemCount,
      next_index: nextIndex,
      batch_start: 0,
      revision: 1,
    });
    const graph = buildRunObservationGraph(
      makeRun({
        for_each_cursors: [makeCursor("receipts", 3, 3), makeCursor("invoices", 7, 1)],
      }),
    );

    await act(async () => {
      render(<WorkflowGraph graph={graph} title="Suivi des commandes" />);
      await Promise.resolve();
    });

    const loopNodes = graph.nodes.filter((node) => node.kind === "loop");
    expect(new Set(loopNodes.map((node) => node.id)).size).toBe(2);

    const buttons = Array.from(document.querySelectorAll("button[data-kind=loop]"));
    expect(buttons).toHaveLength(2);
    const firstBtn = buttons[0];
    const secondBtn = buttons[1];
    if (!firstBtn || !secondBtn) throw new Error("Boutons de boucle attendus");

    await clickNode(firstBtn);
    const firstInspector = screen.getByRole("complementary", {
      name: "Détail du graphe",
    }).textContent;
    expect(firstInspector).toMatch(/Traitées3Total3/);

    await clickNode(secondBtn);
    const secondInspector = screen.getByRole("complementary", {
      name: "Détail du graphe",
    }).textContent;
    expect(secondInspector).toContain("Traitées1Total7");
  });

  it("FIAB-911: ReportsSpace ne substitue pas ni n’exporte un autre rapport lorsqu’une cible demandée est absente", async () => {
    const bus = new FixtureTransport({
      queries: {
        ListProjects: PROJECTS_REPLY,
        ListReports: reply({ items: [makeReportRow(MISSION_M, "Avril")] }),
        GetReportSnapshot: ({ payload }) =>
          reply(makeReportSnapshot(String(payload.report_id), "Avril", 2)),
        SearchAutomations: reply([]),
      },
      commands: { ExportReport: (req) => okReceipt(req) },
    });
    const target: NavigationTarget = {
      kind: "report",
      projectId: PROJECT_A,
      id: RUN_R,
      nonce: 6,
    };

    await act(async () => {
      render(
        <NavigationTargetContext.Provider value={target}>
          <ReportsSpace transport={bus} />
        </NavigationTargetContext.Provider>,
      );
      await Promise.resolve();
    });

    const readIds = bus
      .queries("GetReportSnapshot")
      .map((call) => String(call.request.payload.report_id));
    const exportBtn = screen.queryByText("Exporter");
    if (exportBtn) {
      await clickNode(exportBtn);
    }

    expect(readIds).not.toContain(MISSION_M);
    expect(bus.commands("ExportReport")).toHaveLength(0);
    expect(screen.getByRole("status").textContent).toContain("absent");

    await clickNode(screen.getByText("Avril"));
    await clickNode("Exporter");
    expect(bus.commands("ExportReport").at(-1)?.request.aggregate_id).toBe(MISSION_M);
  });

  it("FIAB-912: BudgetSettings alimente la jauge de capacité depuis la valeur configurée relue même après saisie refusée", async () => {
    const pool = {
      max_active_executions: 5,
      control_reserve_mode: "soft",
      control_reserved_units: 1,
      control_burst_limit: 1,
      checkpoint_escalation_s: 30,
      project_weight: 1,
    };
    const bus = new FixtureTransport({
      queries: {
        GetDaemonStatus: reply({ authority_generation: VERSION_V }),
        ReadSettings: reply({ revision: 2, execution_pool: pool }),
        ListProviderProfiles: reply({ profiles: [] }),
      },
      commands: { SetSettings: (req) => okReceipt(req, { state: "rejected" }) },
    });

    await act(async () => {
      render(<BudgetSettings transport={bus} />);
      await Promise.resolve();
    });

    const readGauge = () =>
      screen.getByTestId("capacity-gauge-chart").getAttribute("aria-label") ?? "";
    expect(readGauge()).toMatch(/configurée 5 sur 50/);

    fireEvent.change(screen.getByLabelText("Nouveau maximum (1 à 50)"), {
      target: { value: "12" },
    });
    const draftGauge = readGauge();
    expect(bus.commands("SetSettings")).toHaveLength(0);

    await clickNode("Enregistrer la capacité");
    const afterGauge = readGauge();

    expect(bus.commands("SetSettings")).toHaveLength(1);
    expect(draftGauge).toMatch(/configurée 5 sur 50/);
    expect(afterGauge).toBe(draftGauge);
  });

  it("FIAB-913: WorkflowRunPreparationFields rejette les entiers JSON non sûrs et nombres non finis avant CreateRun", async () => {
    const bus = new FixtureTransport({
      queries: runPrepQueries(),
      commands: { CreateRun: (req) => okReceipt(req, { state: "rejected" }) },
    });
    const user = userEvent.setup();

    await act(async () => {
      render(
        <WorkflowRunCreateForm
          projectId={PROJECT_A}
          transport={bus}
          onConsult={() => {}}
          onConfirmed={() => {}}
        />,
      );
      await Promise.resolve();
    });

    await user.click(screen.getByText("Préparer une exécution"));
    await screen.findByText("Périmètre de la mission repris");
    await user.click(screen.getByText("Données d’entrée (facultatif)"));

    const input = screen.getByTestId("workflow-run-inputs-json");
    const button = screen.getByRole("button", { name: "Préparer l’exécution" });

    fireEvent.change(input, {
      target: { value: '{"rows":[{"reference":"9007199254740993","count":42}]}' },
    });
    expect(button).toBeEnabled();

    fireEvent.change(input, {
      target: { value: '{"rows":[{"reference":9007199254740993,"count":42}]}' },
    });
    expect(button).toBeDisabled();
    await user.click(button);
    expect(bus.commands("CreateRun")).toHaveLength(0);
  });

  it("FIAB-917: TimelinePanel affiche une mise en attente lorsque la lecture est désactivée malgré un transport connecté", async () => {
    const bus = new FixtureTransport({
      queries: {
        GetActivitySnapshot: reply({ recent_events: [] }),
        SearchEvents: reply({ items: [] }),
      },
      stream: { cursor: { stream_id: STREAM_S, sequence: 1 } },
    });

    const renderPanel = (enabled: boolean) => (
      <TimelinePanel
        transport={bus}
        enabled={enabled}
        connectionStatus="connected"
        projectId={PROJECT_A}
        selectedEventId={null}
        onSelectEvent={() => {}}
      />
    );

    let rerenderPanel: ((ui: React.ReactElement) => void) | null = null;
    await act(async () => {
      const view = render(renderPanel(false));
      rerenderPanel = view.rerender;
      await Promise.resolve();
    });

    const disabledText = document.body.textContent;
    expect(bus.queries("SearchEvents")).toHaveLength(0);
    expect(bus.subscriptions()).toHaveLength(0);
    expect(disabledText).not.toContain("Lecture synchronisée");
    expect(disabledText).not.toContain("Aucun événement enregistré");
    expect(screen.getByRole("status").textContent).toContain("Lecture du journal en attente.");

    await act(async () => {
      rerenderPanel?.(renderPanel(true));
      await Promise.resolve();
    });

    expect(screen.getByText("Flux temps réel actif")).toBeInTheDocument();
    expect(screen.getByTestId("timeline-empty")).toBeInTheDocument();
  });

  it("FIAB-918: ReportComparison attend le second instantané avant de calculer les écarts au lieu d’afficher Non renseigné", async () => {
    const user = userEvent.setup();
    let resolveSecond: ((value: QueryResponse) => void) | null = null;
    const slowSecond = new Promise<QueryResponse>((resolve) => {
      resolveSecond = resolve;
    });

    const bus = new FixtureTransport({
      queries: {
        ListProjects: PROJECTS_REPLY,
        ListReports: reply({
          items: [makeReportRow(MISSION_M, "Avril"), makeReportRow(RUN_R, "Mai")],
        }),
        GetReportSnapshot: ({ payload }) =>
          payload.report_id === RUN_R
            ? slowSecond
            : reply(makeReportSnapshot(MISSION_M, "Avril", 2)),
        SearchAutomations: reply([]),
        CompareReports: reply({
          left_report_id: MISSION_M,
          right_report_id: RUN_R,
          entries: [{ key: "outcome", summary: "outcome (modified)" }],
          missing_sections: [],
          truncated: false,
        }),
      },
    });

    await act(async () => {
      render(<ReportsSpace transport={bus} />);
      await Promise.resolve();
    });

    await user.click(screen.getByText("Comparer avec un autre rapport", { selector: "summary" }));
    await user.click(screen.getByRole("combobox", { name: "Rapport de comparaison" }));
    await user.keyboard("{ArrowDown}");
    await screen.findByRole("option", { name: /Mai/ });
    await user.keyboard("{Enter}");

    const panel = await screen.findByRole("region", { name: "Résultats de la comparaison" });
    const interim = panel.querySelector(".report-deltas")?.textContent ?? "";
    expect(interim).not.toContain("Non renseigné");
    expect(panel.textContent).toContain("Lecture des mesures du second rapport");

    await act(async () => {
      resolveSecond?.(reply(makeReportSnapshot(RUN_R, "Mai", 5)));
      await slowSecond;
    });

    const finalDeltas = panel.querySelector(".report-deltas")?.textContent ?? "";
    expect(finalDeltas).toContain("2 → 5");
    expect(finalDeltas).toContain("+3");
  });

  it("FIAB-919: WorkflowGraph affiche la durée (245 ms, 0 ms, Durée non observée) des actions du graphe d’observations", async () => {
    const makeAction = (n: number, durationMs: number | null) => ({
      action_id: makeId(n),
      step_id: TARGET_T,
      definition_node_id: "verify",
      replay_worker_id: STREAM_S,
      action_type: "calcul",
      state: "observed_success",
      revision: 2,
      ...(durationMs === null ? {} : { duration_ms: durationMs }),
    });
    const graph = buildRunObservationGraph(
      makeRun({
        state: "succeeded",
        replay_actions: [makeAction(81, 245), makeAction(82, 0), makeAction(83, null)],
      }),
    );

    await act(async () => {
      render(<WorkflowGraph graph={graph} title="Suivi du montant" />);
      await Promise.resolve();
    });

    const nodes = Array.from(document.querySelectorAll("button[data-kind=action]"));
    const details: string[] = [];
    for (const node of nodes) {
      await clickNode(node);
      details.push(screen.getByRole("complementary", { name: "Détail du graphe" }).textContent);
    }

    expect(details).toHaveLength(3);
    expect(details[0]).toContain("245 ms");
    expect(details[1]).toContain("0 ms");
    expect(details[2]).toContain("Durée non observée");
  });

  it("FIAB-920: ModelCostComparisonChart calcule le bilan des coûts sur tous les profils indépendamment de leur ordre", () => {
    const locals: ProviderProfileRow[] = Array.from({ length: 6 }, (_, i) =>
      makeProfileRow({
        id: makeId(70 + i),
        model: `modèle-local-${String(i)}`,
        placementClass: "local_loopback",
        dataLocality: "local_only",
      }),
    );
    const paid: ProviderProfileRow = makeProfileRow({
      id: makeId(91),
      model: "gpt-6-luna",
      provider: "openai",
      placementClass: "external_cloud",
      dataLocality: "approved_remote",
    });

    const readMetric = () =>
      screen.getByTestId("model-cost-chart").querySelector("strong")?.textContent ?? "";

    const view = render(<ModelCostComparisonChart profiles={[...locals, paid]} />);
    const paidLast = readMetric();
    expect(screen.getByTestId("model-cost-chart").textContent).toContain(
      "Graphique limité aux six premiers profils.",
    );

    view.rerender(<ModelCostComparisonChart profiles={[paid, ...locals]} />);
    const paidFirst = readMetric();

    expect(paidFirst).toBe(paidLast);
    expect(paidFirst).toBe("6 / 7");
  });

  it("FIAB-923: MissionsSpace transmet state=active à ListMissions quand le filtre actif est activé et garde la case accessible", async () => {
    const completed = Array.from({ length: 50 }, (_, i) =>
      makeMission(makeId(100 + i), `Achevée ${String(i)}`, "succeeded"),
    );
    const active = makeMission(MISSION_M, "Clôturer les comptes", "active");
    const empty = reply({ items: [] });

    const bus = new FixtureTransport({
      queries: {
        ListProjects: PROJECTS_REPLY,
        ListMissions: ({ payload }) =>
          payload.state === "active" || payload.opaque_cursor
            ? reply({ items: [active] })
            : reply({ items: completed, next_cursor: "suite" }),
        ListAgents: empty,
        ListAlerts: empty,
        GetActivitySnapshot: reply({ recent_events: [] }),
      },
    });
    const target: NavigationTarget = {
      kind: "mission",
      projectId: PROJECT_A,
      filter: "active",
      nonce: 1,
    };

    await act(async () => {
      render(
        <NavigationTargetContext.Provider value={target}>
          <MissionsSpace transport={bus} />
        </NavigationTargetContext.Provider>,
      );
      await Promise.resolve();
    });

    expect(screen.getByRole("heading", { name: active.title })).toBeVisible();
    expect(screen.queryByText(/Aucune mission active dans ce projet/)).toBeNull();
    expect(
      bus.queries("ListMissions").some((call) => call.request.payload.state === "active"),
    ).toBe(true);

    await clickNode(screen.getByLabelText("Missions actives uniquement"));
    expect(screen.getByRole("combobox", { name: "Mission" })).toBeInTheDocument();
  });
});
