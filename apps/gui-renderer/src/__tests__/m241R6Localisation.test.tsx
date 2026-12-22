// SPDX-License-Identifier: Apache-2.0
import { describe, expect, it } from "vitest";
import { CHAT_DATE, relativeChatDate } from "../spaces/chat/chatViews";
import { buildChatMarkdown } from "../utils/markdownExport";

describe("M241 185-R6 — Localisation et export Markdown (FIAB-1258, FIAB-1261)", () => {
  it("FIAB-1258 : CHAT_DATE inclut l’année pour distinguer les conversations d’années différentes", () => {
    const now = Date.UTC(2026, 11, 21, 12, 0, 0);
    const ts2024 = Date.UTC(2024, 5, 7, 8, 30, 0);
    const ts2025 = Date.UTC(2025, 5, 7, 8, 30, 0);
    const ts2026 = Date.UTC(2026, 5, 7, 8, 30, 0);

    const formatted = [ts2024, ts2025, ts2026].map((ts) => CHAT_DATE.format(ts));
    expect(new Set(formatted).size).toBe(3);
    expect(formatted[0]).toContain("2024");
    expect(formatted[1]).toContain("2025");
    expect(formatted[2]).toContain("2026");

    const relative = [ts2024, ts2025, ts2026].map((ts) => relativeChatDate(ts, now));
    expect(new Set(relative).size).toBe(3);
    expect(relative[0]).toContain("2024");
    expect(relative[1]).toContain("2025");
    expect(relative[2]).toContain("2026");
  });

  it("FIAB-1261 : buildChatMarkdown conserve l’horodatage UTC exact avec millisecondes et accepte la date zéro", () => {
    const dstBefore = Date.UTC(2026, 9, 25, 0, 15, 0, 0);
    const dstAfter = Date.UTC(2026, 9, 25, 1, 15, 0, 0);
    const subSecondA = Date.UTC(2026, 11, 21, 10, 0, 0, 2);
    const subSecondB = Date.UTC(2026, 11, 21, 10, 0, 0, 998);

    const md = buildChatMarkdown({
      title: "Journal horodaté",
      messages: [
        { role: "user", body: "avant recul", createdAt: dstBefore },
        { role: "assistant", body: "après recul", createdAt: dstAfter },
        { role: "user", body: "ms A", createdAt: subSecondA },
        { role: "user", body: "ms B", createdAt: subSecondB },
        { role: "system", body: "époque zéro", createdAt: 0 },
        { role: "user", body: "sans date", createdAt: null },
      ],
    });

    const headers = md.split("\n").filter((line) => line.startsWith("## "));
    expect(headers).toHaveLength(6);
    expect(headers[0]).toContain("[2026-10-25T00:15:00.000Z]");
    expect(headers[1]).toContain("[2026-10-25T01:15:00.000Z]");
    expect(headers[0]).not.toBe(headers[1]);
    expect(headers[2]).toContain("[2026-12-21T10:00:00.002Z]");
    expect(headers[3]).toContain("[2026-12-21T10:00:00.998Z]");
    expect(headers[2]).not.toBe(headers[3]);
    expect(headers[4]).toContain("[1970-01-01T00:00:00.000Z]");
    expect(headers[5]).toBe("## Vous");
  });
});
