// SPDX-License-Identifier: Apache-2.0
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { TimelinePanel } from "../components/TimelinePanel";
import type { QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const project = "00000000-0000-4000-8000-000000000001";
const cursor = { stream_id: "00000000-0000-4000-8000-000000000002", sequence: 0 };
function reply(result: unknown): QueryResponse {
  return { request_id: project, watermark: cursor, result };
}

async function openJournal(transport: FixtureTransport) {
  await act(async () => {
    render(
      <TimelinePanel
        compact
        transport={transport}
        projectId={project}
        selectedEventId={null}
        onSelectEvent={vi.fn()}
      />,
    );
    await Promise.resolve();
  });
}

it.each([true, false])(
  "distingue l’échec d’abonnement du résultat de la lecture (historique disponible %s)",
  async (readable) => {
    let ready = false;
    const transport = new FixtureTransport({
      queries: readable
        ? {
            SearchEvents: reply({ items: [] }),
            GetActivitySnapshot: reply({ recent_events: [] }),
          }
        : {},
      stream: () => {
        if (!ready) throw new Error("Indisponible");
        return { cursor };
      },
    });
    const user = userEvent.setup();
    await openJournal(transport);
    expect(transport.subscriptions()).toHaveLength(1);
    expect(screen.getByTestId(readable ? "timeline-empty" : "timeline-error")).toBeVisible();
    expect.soft(screen.queryByText("Lecture synchronisée")).toBeNull();
    expect(screen.getByText("Flux temps réel indisponible")).toBeVisible();
    ready = true;
    await user.click(screen.getByRole("button", { name: "Actualiser" }));
    expect(transport.subscriptions()).toHaveLength(2);
    expect(screen.getByText("Flux temps réel actif")).toBeVisible();
    expect(screen.queryByText("Flux temps réel indisponible")).toBeNull();
  },
);

it("sépare la connexion, la fin de flux et la reprise explicite", async () => {
  const transport = new FixtureTransport({
    queries: {
      SearchEvents: reply({ items: [] }),
      GetActivitySnapshot: reply({ recent_events: [] }),
    },
    stream: { cursor },
  });
  const user = userEvent.setup();
  transport.hold("SubscribeEvents");
  await openJournal(transport);
  expect(screen.getByTestId("timeline-empty")).toBeVisible();
  expect.soft(screen.queryByText("Lecture synchronisée")).toBeNull();
  expect(screen.getByText("Connexion au flux…")).toBeVisible();
  await act(async () => {
    await transport.release("SubscribeEvents");
  });
  expect(screen.getByText("Flux temps réel actif")).toBeVisible();
  act(() => {
    transport.cutStream("fin_du_flux");
  });
  expect(screen.getByText(/Flux interrompu.*fin_du_flux/)).toBeVisible();
  expect(screen.queryByText("Flux temps réel actif")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Actualiser" }));
  expect(transport.subscriptions()).toHaveLength(2);
  expect(screen.getByText("Flux temps réel actif")).toBeVisible();
  expect(screen.queryByText(/Flux interrompu/)).toBeNull();
});
