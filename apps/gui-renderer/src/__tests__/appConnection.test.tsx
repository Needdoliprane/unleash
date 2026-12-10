// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { App } from "../App";
import { FixtureTransport } from "../test/fixtureTransport";

// Le statut initial est un prérequis de T-F014-008.
it("attend une réponse du daemon avant d'afficher la connexion IPC", async () => {
  const transport = new FixtureTransport({
    queries: {
      GetDaemonStatus: {
        request_id: "00000000-0000-4000-8000-000000000001",
        result: { mode: "ready" },
      },
    },
  });
  transport.hold("GetDaemonStatus");

  render(<App transport={transport} agentCount={12} eventTotalCount={50} diffLineCount={40} />);

  const header = within(screen.getByRole("banner"));
  const connected = "Connexion locale · connecté";
  expect(header.queryByText(connected)).not.toBeInTheDocument();
  await waitFor(() => {
    expect(transport.queries("GetDaemonStatus")).toHaveLength(1);
  });
  expect(header.queryByText(connected)).not.toBeInTheDocument();
  expect(header.getByText("Connexion locale · connexion…")).toBeInTheDocument();

  await act(async () => {
    await transport.release("GetDaemonStatus");
  });

  const badge = header.getByText(connected);
  expect(badge).toBeInTheDocument();
  expect(badge).toHaveClass("badge", "badge-success");
});

it("distingue les statuts dégradés et garde le badge visible dans Workflows et Paramètres", async () => {
  const user = userEvent.setup();
  const notReadyTransport = new FixtureTransport({
    queries: {
      GetDaemonStatus: {
        request_id: "00000000-0000-4000-8000-000000000001",
        result: { mode: "starting" },
      },
      ListProjects: {
        request_id: "00000000-0000-4000-8000-000000000002",
        result: [],
      },
      ListProviderProfiles: {
        request_id: "00000000-0000-4000-8000-000000000003",
        result: { profiles: [], next_after_profile_id: null },
      },
    },
  });

  const { unmount } = render(
    <App transport={notReadyTransport} agentCount={12} eventTotalCount={50} diffLineCount={40} />,
  );
  const header = within(screen.getByRole("banner"));
  const notReadyBadge = await header.findByText("Connexion locale · service en transition");
  expect(notReadyBadge).toHaveClass("badge", "badge-attention");

  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  expect(header.getByText("Connexion locale · service en transition")).toHaveClass(
    "badge-attention",
  );

  await user.click(screen.getByRole("tab", { name: /^Paramètres/u }));
  expect(header.getByText("Connexion locale · service en transition")).toHaveClass(
    "badge-attention",
  );
  unmount();

  const disconnectedTransport = new FixtureTransport({
    queries: {
      ListProjects: {
        request_id: "00000000-0000-4000-8000-000000000004",
        result: [],
      },
    },
  });
  render(
    <App
      transport={disconnectedTransport}
      agentCount={12}
      eventTotalCount={50}
      diffLineCount={40}
    />,
  );
  const banner = within(screen.getByRole("banner"));
  const disconnectedBadge = await banner.findByText("Connexion locale · déconnecté");
  expect(disconnectedBadge).toHaveClass("badge", "badge-danger");
  await user.click(screen.getByRole("tab", { name: /^Workflows/u }));
  expect(banner.getByText("Connexion locale · déconnecté")).toHaveClass("badge-danger");
});
