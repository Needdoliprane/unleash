// SPDX-License-Identifier: Apache-2.0
// F009 / T-F014-008. Les deux sens d’une page de relations se lisent séparément.
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { MissionDependencies } from "../spaces/MissionDependencies";
import { FixtureTransport } from "../test/fixtureTransport";
const id = (n: number) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");
const center = {
  id: id(1),
  title: "Reliure",
  state: "active",
  projectId: id(2),
  revision: 1,
  ownerRef: "user",
  leaderAgentId: null,
  ownerAgentId: null,
  ownerEpoch: 1,
};
const peers = Array.from({ length: 200 }, (_, i) => ({
  ...center,
  id: id(i + 10),
  title: "Lot " + String(i + 10),
}));
function incoming(n: number, from: boolean) {
  return {
    dependency_id: id(500 + n),
    project_id: center.projectId,
    producer_mission_id: from ? center.id : id(n),
    consumer_mission_id: from ? id(n) : center.id,
    expected_resource_ref: "book-" + String(n),
    condition: {},
    state: "pending",
    revision: 1,
    created_at_ms: 1796119200000 + n,
    updated_at_ms: 1796119200000 + n,
  };
}
async function panel(
  brokenDirection: "producer" | "consumer" | "none",
  brokenPage: number,
  producerPages = 3,
  consumerPages = 3,
) {
  let broken = brokenDirection !== "none";
  const select = vi.fn<(id: string) => void>();
  const bus = new FixtureTransport({
    queries: {
      ListDependencies: ({ payload }) => {
        const from = payload.producer_mission_id === center.id;
        const direction = from ? "producer" : "consumer";
        const page =
          typeof payload.opaque_cursor === "string"
            ? Number(payload.opaque_cursor.split("-")[1])
            : 1;
        if (broken && brokenDirection === direction && page === brokenPage)
          return Promise.reject(new Error("Page différée"));
        const last = page === (from ? producerPages : consumerPages);
        const items = Array.from({ length: last ? 1 : 30 }, (_, i) =>
          incoming((from ? 10 : 110) + (page - 1) * 30 + i, from),
        );
        return {
          request_id: id(999),
          watermark: null,
          result: { items, ...(last ? {} : { next_cursor: direction + "-" + String(page + 1) }) },
        };
      },
    },
  });
  function Viewer() {
    const [attempt, set] = useState(0);
    return (
      <MissionDependencies
        transport={bus}
        mission={center}
        missions={[center, ...peers]}
        attempt={attempt}
        refresh={() => {
          set((n) => n + 1);
        }}
        onSelectMission={select}
      />
    );
  }
  render(<Viewer />);
  fireEvent.click(screen.getByText("Dépendances de la mission"));
  const calls = () => bus.queries("ListDependencies");
  await waitFor(() => {
    expect(calls()).toHaveLength(2);
  });
  const next = () => screen.getByRole("button", { name: "Dépendances suivantes" });
  const advance = async () => {
    fireEvent.click(next());
    await act(async () => {
      await Promise.resolve();
    });
  };
  return {
    calls,
    advance,
    next,
    select,
    retry: async () => {
      broken = false;
      fireEvent.click(screen.getByRole("button", { name: "Réessayer" }));
      await act(async () => {
        await Promise.resolve();
      });
    },
  };
}
it.each(["producer", "consumer"] as const)(
  "ne perd pas le côté %s en erreur en demandant la page suivante",
  async (failed) => {
    const p = await panel(failed, 1);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "lecture des dépendances est incomplète",
    );
    await p.advance();
    expect(
      { lectures: p.calls().length, alerte: screen.queryByRole("alert") !== null },
      "ne pas passer à une page unilatérale",
    ).toEqual({ lectures: 2, alerte: true });
    expect(p.next()).toBeDisabled();
    await p.retry();
    expect(screen.queryByRole("alert")).toBeNull();
    await p.advance();
    expect(
      p
        .calls()
        .slice(-2)
        .map((q) => q.request.payload.opaque_cursor),
    ).toEqual(["producer-2", "consumer-2"]);
    expect(screen.getByRole("button", { name: "Dépendance de Lot 140 à Reliure" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Dépendance de Reliure à Lot 40" })).toBeVisible();
  },
);
it.each(["producer", "consumer"] as const)(
  "la reprise en page deux conserve les deux curseurs malgré une erreur %s",
  async (side) => {
    const p = await panel(side, 2);
    await p.advance();
    expect(await screen.findByRole("alert")).toBeVisible();
    expect(p.next()).toBeDisabled();
    await p.retry();
    expect(
      p
        .calls()
        .slice(-2)
        .map((q) => q.request.payload.opaque_cursor),
    ).toEqual(["producer-2", "consumer-2"]);
    await p.advance();
    expect(
      p
        .calls()
        .slice(-2)
        .map((q) => q.request.payload.opaque_cursor),
    ).toEqual(["producer-3", "consumer-3"]);
    expect(p.next()).toBeDisabled();
  },
);
it.each([true, false])(
  "un côté épuisé n’empêche pas d’avancer, sélection productrice %s",
  async (from) => {
    const p = await panel("none", 0, from ? 2 : 1, from ? 1 : 2);
    expect(p.next()).toBeEnabled();
    await p.advance();
    expect(p.calls()).toHaveLength(3);
    expect(p.calls().at(-1)?.request.payload.opaque_cursor).toBe(
      from ? "producer-2" : "consumer-2",
    );
    fireEvent.click(
      screen.getByRole("button", {
        name: from ? "Dépendance de Reliure à Lot 40" : "Dépendance de Lot 140 à Reliure",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: from ? "Voir Lot 40" : "Voir Lot 140" }));
    expect(p.select).toHaveBeenCalledWith(id(from ? 40 : 140));
    fireEvent.click(screen.getByRole("button", { name: "Première page" }));
    await waitFor(() => {
      expect(p.calls()).toHaveLength(5);
    });
    expect(screen.queryByRole("region", { name: "Détail de la dépendance" })).toBeNull();
  },
);
