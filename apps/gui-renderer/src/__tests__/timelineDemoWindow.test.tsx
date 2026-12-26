// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { TimelinePanel } from "../components/TimelinePanel";
import { buildEventPage } from "../data/m0Fixtures";
import type { TimelineEventItem } from "../ipc/types";

function mount(totalEvents: number, pageSize: number) {
  const opened = vi.fn<(entry: TimelineEventItem) => void>();
  render(
    <TimelinePanel
      demoMode
      totalEvents={totalEvents}
      pageSize={pageSize}
      selectedEventId={null}
      onSelectEvent={opened}
    />,
  );
  const user = userEvent.setup();
  const filter = screen.getByTestId("timeline-filter-input");
  return {
    opened,
    user,
    filter: (value: string) => {
      fireEvent.input(filter, { target: { value } });
    },
    next: screen.getByRole("button", { name: "Page suivante" }),
    previous: screen.getByRole("button", { name: "Page précédente" }),
  };
}

function numbers() {
  return screen
    .queryAllByTestId(/^event-row-/)
    .map((el) => Number(el.dataset.testid?.slice("event-row-".length)));
}

it("traverse les résultats dispersés une fois, remonte et ouvre le bon événement", async () => {
  const { user, filter, next, previous, opened } = mount(41, 3);
  filter("integrationblocked");
  expect(numbers()).toEqual([5, 11, 17]);
  await user.click(next);
  expect(numbers(), "la pagination garde des fenêtres disjointes").toEqual([23, 29, 35]);
  await user.click(screen.getByTestId("event-row-29"));
  expect(opened).toHaveBeenCalledTimes(1);
  expect(opened.mock.calls[0]?.[0].envelope.sequence).toBe(29);
  await user.click(next);
  expect(numbers()).toEqual([41]);
  expect(next).toBeDisabled();
  expect(screen.getByText("Fenêtre : 7..7")).toBeVisible();
  await user.click(previous);
  expect(numbers()).toEqual([23, 29, 35]);
  await user.click(previous);
  expect(numbers()).toEqual([5, 11, 17]);
  expect(previous).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "Fin (7)" }));
  expect(numbers()).toEqual([41]);
});
it("n’emprunte pas les dernières lignes de la page précédente si le total est incomplet", async () => {
  const { user, next, previous } = mount(8, 3);
  expect(numbers()).toEqual([1, 2, 3]);
  await user.click(next);
  expect(numbers()).toEqual([4, 5, 6]);
  await user.click(next);
  expect(numbers(), "la pagination garde des fenêtres disjointes").toEqual([7, 8]);
  await user.click(previous);
  expect(numbers()).toEqual([4, 5, 6]);
});
it("retrouve une seule correspondance éloignée et revient au début après effacement", () => {
  const { filter, next, previous } = mount(100000, 5);
  filter("#99999 ");
  expect(numbers(), "la pagination garde des fenêtres disjointes").toEqual([99999]);
  expect(next).toBeDisabled();
  expect(previous).toBeDisabled();
  filter("aucune-correspondance");
  expect(numbers()).toEqual([]);
  expect(next).toBeDisabled();
  expect(previous).toBeDisabled();
  expect(screen.getByText("Fenêtre : 0..0")).toBeVisible();
  filter("");
  expect(numbers()).toEqual([1, 2, 3, 4, 5]);
});
it("préserve les deux dernières pages complètes du journal de charge", async () => {
  const { user, previous } = mount(100000, 200);
  await user.click(screen.getByRole("button", { name: "Fin (100 000)" }));
  expect(screen.getByText("Fenêtre : 99801..100000")).toBeVisible();
  await user.click(previous);
  expect(screen.getByText("Fenêtre : 99601..99800")).toBeVisible();
  expect(screen.getByTestId("event-row-99601")).toBeVisible();
  expect(screen.getAllByRole("listitem").length).toBeLessThan(80);
});
it("ne s’arrête pas avant la première occurrence rare et limite chaque page de données", () => {
  const rare = buildEventPage(0, 3, "worker-0977", 3000);
  expect(
    rare.items.map((row) => row.envelope.sequence),
    "la pagination garde des fenêtres disjointes",
  ).toEqual([977, 1954, 2931]);
  expect(rare.cursor.sequence).toBe(3000);
  expect(buildEventPage(0, 400, "", 3000).items).toHaveLength(200);
});
