// SPDX-License-Identifier: Apache-2.0
import { render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { HumanTime, formatRelativeTimeFr, formatExactTimeFr } from "../components/ui/HumanTime";

const now = new Date(2026, 0, 31, 12, 0, 0).getTime();
afterEach(() => {
  vi.restoreAllMocks();
});

it.each([
  [44, "à l’instant"],
  [45, "il y a 1 min"],
  [59 * 60, "il y a 59 min"],
  [60 * 60, "il y a 1 h"],
  [23 * 3600, "il y a 23 h"],
  [24 * 3600, "hier"],
  [48 * 3600, "avant-hier"],
  [3 * 86400, "il y a 3 j"],
  [29 * 86400, "il y a 29 j"],
  [-5, "dans quelques secondes"],
  [-60, "dans 1 min"],
  [-59 * 60, "dans 59 min"],
] as const)("situe l’événement à un écart de %i secondes", (elapsed, expected) => {
  const event = new Date(now - elapsed * 1000);
  expect(formatRelativeTimeFr(event, now), "âge de l’événement").toBe(expected);
  expect(formatRelativeTimeFr(event.toISOString(), now)).toBe(expected);
  expect(formatRelativeTimeFr(event.getTime(), now)).toBe(expected);
});

it("bascule au calendrier à partir de trente jours ou d’une heure dans le futur", () => {
  expect(formatRelativeTimeFr(now - 30 * 86400000, now)).toMatch(/^1 janv\. 2026$/u);
  expect(formatRelativeTimeFr(now + 3600000, now)).toMatch(/^31 janv\. 2026$/u);
});

it("garde les deux instants du recul d’heure et l’époque Unix dans les attributs", () => {
  vi.spyOn(Date, "now").mockReturnValue(now);
  const { container, rerender } = render(<HumanTime value={0} />);
  expect(container.querySelector("time")).toHaveAttribute("datetime", "1970-01-01T00:00:00.000Z");
  for (const iso of ["2026-10-25T00:30:00.125Z", "2026-10-25T01:30:00.125Z"]) {
    rerender(<HumanTime value={iso} prefix="Observé" className="mesure" />);
    const time = container.querySelector("time");
    expect(time).toHaveAttribute("datetime", iso);
    expect(time).toHaveAttribute("title", formatExactTimeFr(iso) + " (" + iso + ")");
    expect(time).toHaveClass("human-time", "mesure");
    expect(time?.textContent).toMatch(/^Observé /u);
  }
});

it("sépare valeur textuelle conservée et date inconnue", () => {
  const unusable = new Date(NaN);
  const { container, rerender } = render(<HumanTime value={unusable} />);
  expect(container.querySelector("time")).toBeNull();
  expect(container).toHaveTextContent("Date inconnue");
  expect(formatExactTimeFr(unusable)).toBe("");
  expect(formatRelativeTimeFr(NaN, now)).toBe("Date inconnue");
  rerender(<HumanTime value="Sans date" />);
  expect(container).toHaveTextContent("Sans date");
  expect(formatExactTimeFr("Sans date")).toBe("Sans date");
  expect(formatRelativeTimeFr("Sans date", now)).toBe("Sans date");
});
