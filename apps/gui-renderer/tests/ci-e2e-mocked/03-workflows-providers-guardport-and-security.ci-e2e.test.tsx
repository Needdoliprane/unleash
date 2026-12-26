// SPDX-License-Identifier: Apache-2.0
import { describe, expect, it, vi } from "vitest";
import { buildSafeFallbackMarkdownAst, sanitizeHttpUrl } from "../../src/ipc/tauriBridge";
import {
  createSseParser,
  createWebTransportAdapter,
  formatReadableWorkspaceLabel,
  formatWorkspaceScopeTooltip,
  parseSseEventId,
  sanitizeScribePublicUrl,
  type SseFrame,
} from "../../src/ipc/webBridge";
import { createHermeticWebBackend } from "./hermeticWebBackend";

describe("@ci-hermetic E2E 03 — Security boundaries, hostile inputs, XSS neutralization & HTTP error taxonomy", () => {
  it("neutralizes hostile Markdown HTML/SVG/javascript:/credential URLs over /api/v1/markdown", async () => {
    const backend = createHermeticWebBackend();
    const adapter = createWebTransportAdapter({ fetchImpl: backend.fetch });
    await adapter.fetchAuthStatus();

    const hostileMd = [
      "# Rapport Sécurité",
      "<script>alert(1)</script>",
      "<svg onload=alert(2)>",
      "- [XSS](javascript:alert(3))",
      "- [Creds](https://user:secret@example.com/p)",
      "- [Safe](https://docs.ovpt.invalid/guide)",
      "> Citation vérifiée",
      "```ts",
      "const safe = true;",
      "```",
    ].join("\n");

    const ast = await adapter.renderMarkdownAst(hostileMd);
    expect(ast.blocked_raw_html_count).toBeGreaterThanOrEqual(2);
    expect(ast.blocked_url_count).toBeGreaterThanOrEqual(2);
    const serialized = JSON.stringify(ast);
    expect(serialized).not.toContain("javascript:alert");
    expect(serialized).not.toContain("user:secret");
    expect(serialized).toContain("https://docs.ovpt.invalid/guide");

    // Direct helper double-check for hostile URL protocols
    expect(sanitizeHttpUrl("javascript:alert(1)")).toBeNull();
    expect(sanitizeHttpUrl("data:text/html,<script>1</script>")).toBeNull();
    expect(sanitizeHttpUrl("https://user:pass@host.test/")).toBeNull();
    expect(sanitizeHttpUrl("https://valid.test/path")).toBe("https://valid.test/path");

    // Scribe public URL allows HTTPS or loopback HTTP only, without query/hash/credentials
    expect(sanitizeScribePublicUrl("https://scribe.ovpt.test/")).toBe("https://scribe.ovpt.test");
    expect(sanitizeScribePublicUrl("http://127.0.0.1:8080/")).toBe("http://127.0.0.1:8080");
    expect(sanitizeScribePublicUrl("http://remote-plain.test/")).toBeNull();
    expect(sanitizeScribePublicUrl("https://scribe.ovpt.test/?token=leak")).toBeNull();

    // Direct fallback AST coverage check
    const directAst = buildSafeFallbackMarkdownAst("<img src=x onerror=alert(1)>");
    expect(directAst.blocked_raw_html_count).toBe(1);
  });

  it("blocks forbidden internal daemon operations before network dispatch", async () => {
    const backend = createHermeticWebBackend();
    const adapter = createWebTransportAdapter({ fetchImpl: backend.fetch });
    await adapter.fetchAuthStatus();

    for (const op of ["Hello", "RecordClaim", "RecordObservation", "RecordJudgment"] as const) {
      await expect(adapter.executeQuery(op, { project_id: null, payload: {} })).rejects.toThrow(
        /Opération interdite/,
      );
    }
    expect(backend.calls.some((c) => c.pathname.includes("/Hello"))).toBe(false);
  });

  it("distinguishes business 403 ScopeDenied (session kept) vs proxy 403/401/410 kill-switch (session revoked) and 409/413/429/503", async () => {
    const onAuthRequired = vi.fn();
    const backend = createHermeticWebBackend({
      queryOverrides: {
        GetOverview: () =>
          new Response(
            JSON.stringify({
              code: "ScopeDenied",
              reason_code: "WORKSPACE_MISMATCH",
              retry_class: "never",
              message: "Hors périmètre workspace.",
            }),
            { status: 403, headers: { "Content-Type": "application/json" } },
          ),
        GetHealth: () =>
          new Response(JSON.stringify({ error: "proxy_revoked" }), {
            status: 403,
            headers: { "Content-Type": "application/json" },
          }),
        ListProjects: () =>
          new Response(
            JSON.stringify({
              code: "RevisionConflict",
              reason_code: "STALE_EVIDENCE",
              retry_class: "never",
              message: "Révision périmée.",
            }),
            { status: 409, headers: { "Content-Type": "application/json" } },
          ),
        ListRuns: () => new Response("rate limited", { status: 429 }),
        ListReports: () => new Response("unavailable", { status: 503 }),
      },
      commandOverrides: {
        CreateProject: () => new Response("payload too large", { status: 413 }),
      },
    });
    const adapter = createWebTransportAdapter({
      fetchImpl: backend.fetch,
      onAuthRequired,
    });
    await adapter.fetchAuthStatus();

    // Business 403 with GuiErrorPayload does NOT revoke session
    await expect(
      adapter.executeQuery("GetOverview", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Hors périmètre/);
    expect(onAuthRequired).not.toHaveBeenCalled();

    // 409 / 413 / 429 / 503 propagate structured errors cleanly
    await expect(
      adapter.executeQuery("ListProjects", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Révision périmée/);
    await expect(
      adapter.submitCommand("CreateProject", {
        project_id: null,
        aggregate_id: "00000000-0000-4000-8000-000000000201",
        expected_revision: 0,
        command_id: "00000000-0000-4000-8000-00000000c333",
        payload: {},
      }),
    ).rejects.toThrow(/HTTP 413/);
    await expect(
      adapter.executeQuery("ListRuns", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Trop de tentatives/);
    await expect(
      adapter.executeQuery("ListReports", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Service indisponible/);

    // Proxy 403 WITHOUT GuiErrorPayload triggers immediate session revocation
    await expect(
      adapter.executeQuery("GetHealth", { project_id: null, payload: {} }),
    ).rejects.toThrow(/Accès refusé/);
    expect(onAuthRequired).toHaveBeenCalledTimes(1);
  });

  it("parses chunked UTF-8 SSE frames with BOM, CRLF split, comments and rejects malformed event IDs", () => {
    const frames: SseFrame[] = [];
    const parser = createSseParser((frame) => frames.push(frame));
    const enc = new TextEncoder();

    // BOM + keepalive comment + CRLF split across chunks + multi-line data
    parser.feed("\uFEFF: keepalive\r");
    parser.feed("\nid: stream-a:42\r\nevent: update\r\ndata: line1\ndata: line2\n\n");
    // UTF-8 multi-byte character split across chunks
    const euro = enc.encode("data: coût €\n\n");
    parser.feed(euro.subarray(0, 12));
    parser.feed(euro.subarray(12));
    // Null byte in id is ignored per WHATWG SSE spec
    parser.feed("id: bad\0id\ndata: payload\n\n");
    parser.flush();

    expect(frames).toHaveLength(3);
    expect(frames[0]).toEqual({
      id: "stream-a:42",
      hasId: true,
      event: "update",
      data: "line1\nline2",
    });
    expect(frames[1]?.data).toBe("coût €");
    expect(frames[2]?.hasId).toBe(false);

    expect(parseSseEventId("stream-a:42")).toEqual({ stream_id: "stream-a", sequence: 42 });
    expect(parseSseEventId("invalid")).toBeNull();
    expect(parseSseEventId(":42")).toBeNull();
    expect(parseSseEventId("stream:abc")).toBeNull();

    // Workspace label & tooltip helpers never leak raw UUIDs
    expect(formatReadableWorkspaceLabel("00000000-0000-4000-8000-000000000101", "public")).toBe(
      "Commun",
    );
    expect(formatReadableWorkspaceLabel(null, "ws-ops-qa")).toBe("OPS QA");
    expect(formatReadableWorkspaceLabel(null, "00000000-0000-4000-8000-000000000101")).toBe(
      "Workspace actif",
    );
    expect(
      formatWorkspaceScopeTooltip({ confined: true, allow_public_workspace_read: false }),
    ).toContain("uniquement");
    expect(
      formatWorkspaceScopeTooltip({ confined: false, allow_public_workspace_read: true }),
    ).toContain("Commun");
  });
});
