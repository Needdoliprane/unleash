// SPDX-License-Identifier: Apache-2.0

import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { BudgetAllocationChart } from "../components/charts/BudgetAllocationChart";
import { CapacityGaugeChart } from "../components/charts/CapacityGaugeChart";
import { OverviewActivityChart } from "../components/charts/OverviewActivityChart";
import { ProviderFleetChart } from "../components/charts/ProviderFleetChart";
import { WorkflowRunFlowChart } from "../components/charts/WorkflowRunFlowChart";
import { HumanTime, formatRelativeTimeFr } from "../components/ui/HumanTime";
import { HumanUserChip } from "../components/ui/HumanUserChip";
import { PlacementBadge, TlsSecurityBadge } from "../components/ui/PlacementBadge";
import { TechnicalDetails } from "../components/ui/TechnicalDetails";
import { ToastProvider } from "../components/ui/ToastProvider";
import { resolveHumanActor } from "../components/ui/humanIdentity";
import { parseWebAuthStatus, type WebAuthStatus } from "../ipc/webBridge";
import { KnowledgeSpace } from "../spaces/KnowledgeSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000901";

function okQuery(result: unknown) {
  return {
    request_id: "00000000-0000-4000-8000-000000000099",
    result,
  };
}

function makeSession(overrides: Partial<WebAuthStatus> = {}): WebAuthStatus {
  return {
    auth_mode: "oidc",
    authenticated: true,
    actor_label: "oidc:21eacd29-6fbf-4a76-b5fd-2bc427b906c0",
    csrf_token: "csrf-test",
    unauthenticated_remote_warning: false,
    remote_mode: true,
    secure_context_required_for_clipboard: true,
    capabilities: { secret_write_only: false, remote_oauth: false },
    ...overrides,
  };
}

describe("Certification UI/UX 2026 — Human-first, Dataviz & Console Zéro Erreur", () => {
  it("P0-UI-01 : parseWebAuthStatus accepte display_name optionnel et HumanUserChip n’expose jamais d’UUID brut", async () => {
    const user = userEvent.setup();
    const rawUuid = "21eacd29-6fbf-4a76-b5fd-2bc427b906c0";
    const parsedWithDisplayName = parseWebAuthStatus({
      ...makeSession(),
      display_name: "Louis Dupont",
    });
    expect(parsedWithDisplayName?.display_name).toBe("Louis Dupont");

    // 1. Avec display_name fourni par /api/v1/auth/status
    const first = render(
      <ToastProvider>
        <HumanUserChip session={makeSession({ display_name: "Louis Dupont" })} />
      </ToastProvider>,
    );
    const chip = screen.getByTestId("remote-actor-badge");
    expect(chip).toHaveTextContent("Louis Dupont");
    expect(chip).not.toHaveTextContent(rawUuid);
    expect(chip).not.toHaveTextContent("oidc:");

    // L'identifiant technique reste replié dans "Détails techniques"
    await user.click(chip);
    const details = screen.getByText("Détails techniques").closest("details");
    expect(details?.open).toBe(false);
    first.unmount();

    // 2. Sans display_name (fallback sûr : jamais d'UUID affiché)
    const fallbackActor = resolveHumanActor(makeSession({ display_name: null }));
    expect(fallbackActor.displayName).toBe("Opérateur SSO");
    expect(fallbackActor.displayName).not.toContain(rawUuid);
  });

  it("P0-UI-03 : rend les graphiques Recharts (Capacité, Activité, Budget, Flotte IA, Workflow) avec SVG et accessibilité", () => {
    const { container } = render(
      <div>
        <CapacityGaugeChart
          activeSlots={2}
          configuredLimit={5}
          hardMaxLimit={50}
          controlReservedUnits={1}
          controlReserveMode="soft"
        />
        <OverviewActivityChart
          data={[
            { label: "Projets", count: 4, tone: "primary" },
            { label: "Missions", count: 2, tone: "success" },
          ]}
          qualifiedModels={2}
          totalModels={3}
        />
        <BudgetAllocationChart previewLimitUsd={25} modelPolicyCount={2} />
        <ProviderFleetChart
          profiles={[
            {
              id: "p1",
              version: 1,
              reference: "provider-profile:p1:1",
              provider: "ollama",
              model: "qwen2.5-coder:32b",
              dataLocality: "local_only",
              placementClass: "local_loopback",
              tls: null,
              maxInflight: 4,
              extraHeaders: {},
              declaredCapabilities: [],
              qualification: "qualified",
              subjectStatus: null,
            },
            {
              id: "p2",
              version: 1,
              reference: "provider-profile:p2:1",
              provider: "google_gemini",
              model: "gemini-2.5-flash",
              dataLocality: "approved_remote",
              placementClass: "external_cloud",
              tls: null,
              maxInflight: 8,
              extraHeaders: {},
              declaredCapabilities: [],
              qualification: "required",
              subjectStatus: null,
            },
          ]}
        />
        <WorkflowRunFlowChart
          state="running"
          stepCount={3}
          batchCompleted={4}
          batchFailed={1}
          batchTotal={8}
        />
      </div>,
    );

    expect(screen.getByTestId("capacity-gauge-chart")).toBeInTheDocument();
    expect(screen.getByTestId("overview-activity-chart")).toBeInTheDocument();
    expect(screen.getByTestId("budget-allocation-chart")).toBeInTheDocument();
    expect(screen.getByTestId("provider-fleet-chart")).toBeInTheDocument();
    expect(screen.getByTestId("workflow-run-flow-chart")).toBeInTheDocument();
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(5);

    // P3-UI-01: BudgetAllocationChart Y-axis labels stay on a single line (no tspan wrap)
    const budgetChart = screen.getByTestId("budget-allocation-chart");
    const yTickTexts = Array.from(budgetChart.querySelectorAll("text")).map(
      (node) => node.textContent,
    );
    expect(yTickTexts).toContain("Alerte (70 %)");
    expect(yTickTexts).toContain("Critique (90 %)");
    expect(yTickTexts).toContain("Plafond");
    for (const node of budgetChart.querySelectorAll("text")) {
      if (node.textContent === "Critique (90 %)") {
        expect(node.querySelectorAll("tspan")).toHaveLength(0);
      }
    }
  });

  it("P1-UI-04 : KnowledgeSpace ne déclenche pas BrowseResources au montage (zéro 403 prématuré) mais seulement à l’ouverture", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas" }]),
        SearchKnowledge: okQuery({
          coverage_status: "complete",
          freshness_status: "fresh",
          items: [],
        }),
        BrowseResources: okQuery({ items: [] }),
      },
    });

    render(<KnowledgeSpace transport={transport} />);
    await screen.findByText("Aucune connaissance indexée pour ce projet.");
    expect(transport.queries("BrowseResources")).toHaveLength(0);

    await user.click(screen.getByText("Documents connectés", { selector: "summary" }));
    await screen.findByText("Aucun document connecté à ce projet.");
    expect(transport.queries("BrowseResources").length).toBeGreaterThanOrEqual(1);
  });

  it("affiche les badges de souveraineté (Local / Auto-hébergé / Cloud), dates relatives et Détails techniques avec Copier l’ID", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    const fiveMinutesAgo = Date.now() - 5 * 60 * 1000;
    expect(formatRelativeTimeFr(fiveMinutesAgo)).toBe("il y a 5 min");

    render(
      <ToastProvider>
        <div>
          <PlacementBadge placementClass="local_loopback" dataLocality="local_only" />
          <PlacementBadge placementClass="self_hosted_private" dataLocality="approved_remote" />
          <PlacementBadge placementClass="external_cloud" dataLocality="approved_remote" />
          <TlsSecurityBadge
            tls={{ caCertFile: "/ca.pem", clientCertFile: "/c.pem", clientKeyFile: "/k.pem" }}
          />
          <HumanTime value={fiveMinutesAgo} />
          <TechnicalDetails
            entries={[{ label: "Identifiant", value: "abc-123-tech-id", copyable: true }]}
          />
        </div>
      </ToastProvider>,
    );

    expect(screen.getByText("Local")).toBeVisible();
    expect(screen.getByText("Auto-hébergé")).toBeVisible();
    expect(screen.getByText("Cloud")).toBeVisible();
    expect(screen.getByText("CA privée + mTLS")).toBeVisible();
    expect(screen.getByText("il y a 5 min")).toBeVisible();

    const summary = screen.getByText("Détails techniques").closest("summary");
    expect(summary?.closest("details")?.open).toBe(false);
    // P3-UI-02: single crisp chevron icon (no duplicate "> >_" icons)
    expect(summary?.querySelectorAll("svg")).toHaveLength(1);
    if (summary) await user.click(summary);
    await user.click(screen.getByRole("button", { name: "Copier Identifiant" }));
    expect(writeText).toHaveBeenCalledWith("abc-123-tech-id");
  });
});
