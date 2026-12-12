// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { buildSafeFallbackMarkdownAst, sanitizeHttpUrl } from "../ipc/tauriBridge";
import type { MarkdownDocumentAst } from "../ipc/types";
import { ChatMarkdown } from "../spaces/chat/ChatMarkdown";
import { FixtureTransport } from "../test/fixtureTransport";

describe("AC-F014-014 — Neutralisation des injections et absence de canari secret", () => {
  it("rend inertes les injections HTML, SVG, attributs onload/onerror et URLs javascript:/data:", async () => {
    const hostileMarkdown = [
      "# Titre <script>window.__xss=1</script>",
      "",
      '<svg onload="alert(1)"><script>alert(2)</script></svg>',
      "",
      '<img src=x onerror="alert(3)">',
      "",
      "[Lien piege](javascript:alert(4))",
      "",
      "[Data piege](data:text/html,<script>alert(5)</script>)",
      "",
      "[Lien autorise](https://example.org/docs)",
    ].join("\n");

    const ast = buildSafeFallbackMarkdownAst(hostileMarkdown);
    expect(ast.blocked_raw_html_count).toBeGreaterThanOrEqual(2);
    expect(ast.blocked_url_count).toBe(2);

    const { container } = render(
      <App agentCount={10} eventTotalCount={10} diffLineCount={20} initialReportAst={ast} />,
    );
    const user = userEvent.setup();
    await user.click(screen.getByRole("tab", { name: "Vue d'ensemble" }));
    await user.click(screen.getByText("État du système et activité détaillée"));
    const reportRegion = await screen.findByTestId("markdown-ast-report");

    // Aucun élément HTML exécutable injecté dans le DOM
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector("svg[onload]")).toBeNull();
    expect(container.querySelector("img[onerror]")).toBeNull();

    // Aucun lien javascript: ou data: dans le DOM
    const anchors = Array.from(container.querySelectorAll("a"));
    for (const anchor of anchors) {
      const href = anchor.getAttribute("href") ?? "";
      expect(href.startsWith("https://") || href.startsWith("http://")).toBe(true);
    }

    expect(reportRegion.textContent).toContain("Lien autorise");
    expect(reportRegion.textContent).toContain("[URL bloquée]");
    expect(sanitizeHttpUrl("javascript:alert(1)")).toBeNull();
    expect(sanitizeHttpUrl("data:text/html,hi")).toBeNull();
    expect(sanitizeHttpUrl("https://user:secret@unleash.local/doc")).toBeNull();
    expect(sanitizeHttpUrl("http://token@localhost:8080/api")).toBeNull();
    expect(sanitizeHttpUrl("https://user:@example.org/")).toBeNull();
    expect(sanitizeHttpUrl("https://unleash.local/doc")).toBe("https://unleash.local/doc");
  });

  it("n'expose aucun secret canari dans le DOM, localStorage ou sessionStorage", () => {
    const canarySecret = "UNLEASH_CANARY_SECRET_9f3c7a12";
    const inspectStorage = (storage: Storage | undefined): void => {
      if (!storage || typeof storage.getItem !== "function") {
        return;
      }
      for (let i = 0; i < storage.length; i += 1) {
        const key = storage.key(i);
        if (key !== null) {
          expect(storage.getItem(key) ?? "").not.toContain(canarySecret);
        }
      }
    };

    const { container } = render(<App agentCount={10} eventTotalCount={10} diffLineCount={20} />);
    expect(container.textContent).not.toContain(canarySecret);
    for (const el of Array.from(container.querySelectorAll("*"))) {
      for (const attr of Array.from(el.attributes)) {
        expect(attr.value).not.toContain(canarySecret);
      }
    }

    inspectStorage(window.localStorage);
    inspectStorage(window.sessionStorage);
  });

  it("renders_hostile_link_nodes_inert", async () => {
    const hostileAst: MarkdownDocumentAst = {
      truncated: false,
      total_nodes: 6,
      blocked_raw_html_count: 0,
      blocked_url_count: 0,
      blocks: [
        {
          kind: "paragraph",
          children: [
            {
              kind: "link",
              href: "javascript:alert(1)",
              title: null,
              children: [{ kind: "text", text: "XSS-JS" }],
            },
            {
              kind: "link",
              href: "data:text/html,<script>alert(2)</script>",
              title: null,
              children: [{ kind: "text", text: "XSS-DATA" }],
            },
            {
              kind: "link",
              href: "vbscript:msgbox(3)",
              title: null,
              children: [{ kind: "text", text: "XSS-VBS" }],
            },
            {
              kind: "link",
              href: "https://user:pass@evil.example/steal",
              title: null,
              children: [{ kind: "text", text: "XSS-USERINFO" }],
            },
            {
              kind: "link",
              href: "https://example.org/safe",
              title: "Sûr",
              children: [{ kind: "text", text: "SAFE-LINK" }],
            },
          ],
        },
      ],
    };

    const transport = new FixtureTransport({
      markdown: () => hostileAst,
    });

    const chatRender = render(<ChatMarkdown body="raw-ast-hostile" transport={transport} />);
    await screen.findByText("SAFE-LINK");
    const chatAnchors = Array.from(chatRender.container.querySelectorAll("a"));
    expect(chatAnchors).toHaveLength(1);
    expect(chatAnchors[0]?.getAttribute("href")).toBe("https://example.org/safe");
    expect(chatAnchors[0]?.textContent).toBe("SAFE-LINK");
    for (const label of ["XSS-JS", "XSS-DATA", "XSS-VBS", "XSS-USERINFO"]) {
      expect(chatRender.container.textContent).toContain(label);
    }
    chatRender.unmount();

    const reportRender = render(
      <DiffAndReportPanel diff={null} reportAst={hostileAst} mode="report" />,
    );
    const reportRegion = reportRender.getByTestId("markdown-ast-report");
    const reportAnchors = Array.from(reportRegion.querySelectorAll("a"));
    expect(reportAnchors).toHaveLength(1);
    expect(reportAnchors[0]?.getAttribute("href")).toBe("https://example.org/safe");
    expect(reportAnchors[0]?.textContent).toBe("SAFE-LINK");
    for (const label of ["XSS-JS", "XSS-DATA", "XSS-VBS", "XSS-USERINFO"]) {
      expect(reportRegion.textContent).toContain(label);
    }
  });

  it("CDX-UNL-032: rend de façon inerte un JSON AST exact issu de unleash-gui-core (pulldown-cmark)", async () => {
    // Charge exactement la forme JSON sérialisée par `unleash_gui_core::markdown::parse_markdown_ast`
    // (pulldown-cmark Rust) pour un document contenant HTML brut, SVG/onerror, javascript:/data: et lien sûr.
    const rustSerializedAstJson = JSON.stringify({
      blocks: [
        {
          kind: "heading",
          level: 1,
          children: [{ kind: "text", text: "Rapport Rust AST" }],
        },
        {
          kind: "paragraph",
          children: [
            { kind: "text", text: "[HTML bloqué]" },
            { kind: "text", text: " " },
            { kind: "text", text: "[URL bloquée]" },
            { kind: "text", text: " " },
            {
              kind: "link",
              href: "https://unleash.example/audit",
              title: null,
              children: [{ kind: "text", text: "Lien vérifié" }],
            },
          ],
        },
        {
          kind: "code_block",
          language: "html",
          code: "<script>window.__never=1</script><svg onload=alert(1)>",
        },
      ],
      truncated: false,
      total_nodes: 9,
      blocked_raw_html_count: 1,
      blocked_url_count: 1,
    });
    const parsedFromRust = JSON.parse(rustSerializedAstJson) as MarkdownDocumentAst;
    const transport = new FixtureTransport({
      markdown: () => parsedFromRust,
    });

    const { container } = render(<ChatMarkdown body="# Rapport Rust AST" transport={transport} />);
    await screen.findByText("Lien vérifié");

    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector("svg")).toBeNull();
    expect(container.querySelector("img")).toBeNull();
    const anchors = Array.from(container.querySelectorAll("a"));
    expect(anchors).toHaveLength(1);
    expect(anchors[0]?.getAttribute("href")).toBe("https://unleash.example/audit");
    expect(container.querySelector("pre code")?.textContent).toBe(
      "<script>window.__never=1</script><svg onload=alert(1)>",
    );
  });
});
