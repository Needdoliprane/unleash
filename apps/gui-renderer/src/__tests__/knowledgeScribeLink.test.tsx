// SPDX-License-Identifier: Apache-2.0
import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import { parseWebAuthStatus } from "../ipc/webBridge";
import type { TransportAdapter } from "../ipc/types";
import { KnowledgeSpace } from "../spaces/KnowledgeSpace";

const PROJECT_ID = "11111111-1111-4111-8111-111111111111";

function buildTransport(entries: readonly Record<string, unknown>[]): TransportAdapter {
  return {
    executeQuery: (op) => {
      if (op === "ListProjects") {
        return Promise.resolve({
          request_id: "req-projects",
          result: {
            projects: [{ project_id: PROJECT_ID, name: "OVPT FinOps Atlas", repositories: [] }],
          },
        });
      }
      if (op === "SearchKnowledge") {
        return Promise.resolve({
          request_id: "req-knowledge",
          result: {
            freshness_status: "fresh",
            coverage_status: "complete",
            entries,
            limitations: [],
          },
        });
      }
      return Promise.resolve({ request_id: "req-other", result: { items: [] } });
    },
    submitCommand: () => Promise.reject(new Error("unexpected command")),
    subscribeEvents: () =>
      Promise.resolve({
        subscription_id: "sub-1",
        cursor: { stream_id: "stream-1", sequence: 0 },
        close: () => {},
      }),
    renderMarkdownAst: () =>
      Promise.resolve({
        blocks: [],
        total_nodes: 0,
        truncated: false,
        blocked_raw_html_count: 0,
        blocked_url_count: 0,
      }),
    listExposedOperations: () => Promise.resolve([]),
  };
}

function runtimeWithScribe(scribePublicUrl: string | null): RuntimeContextValue {
  return {
    runtimeMode: "web",
    remoteSession: null,
    persistentWorkspace: null,
    scribePublicUrl,
    allowLocalApiKeys: true,
    hasNativeSecretChannel: false,
    hasAifmConfigured: true,
    localOnlyEnforced: false,
    sseConnected: true,
    openProviderWizard: () => {},
    openWorkflowWizard: () => {},
    openQuickModelSwitch: () => {},
    openSecurityGuard: () => {},
    openDiffWorkspace: () => {},
    openTerminalActivity: () => {},
  };
}

describe("KnowledgeSpace — raccourci documentaire OVPT Scribe (#doc/<doc_id>)", () => {
  it("parse scribe_public_url HTTPS/loopback et rejette les schémas dangereux", () => {
    const valid = parseWebAuthStatus({
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:op",
      csrf_token: "csrf-1",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
      scribe_public_url: "https://scribe.ovpt.test/",
    });
    expect(valid?.scribe_public_url).toBe("https://scribe.ovpt.test");

    const unsafe = parseWebAuthStatus({
      auth_mode: "oidc",
      authenticated: true,
      actor_label: "oidc:op",
      csrf_token: "csrf-1",
      unauthenticated_remote_warning: false,
      remote_mode: true,
      secure_context_required_for_clipboard: true,
      capabilities: { secret_write_only: false, remote_oauth: false },
      scribe_public_url: "javascript:alert(1)",
    });
    expect(unsafe?.scribe_public_url).toBeUndefined();
  });

  it("affiche un lien #doc/<doc_id> uniquement si OVPT_SCRIBE_PUBLIC_URL et aifm_doc_id existent", async () => {
    const entries = [
      {
        entry_id: "entry-aifm",
        title: "Rapport FinOps T4 — Pages CDR",
        kind: "document",
        freshness: "fresh",
        provenance: {
          source_kind: "aifm_cdr_artifact",
          source_ref: "aifm_doc:doc-finops-2026-q4",
          observed_at_ms: 1_765_000_000_000,
        },
      },
      {
        entry_id: "entry-local",
        title: "Notes locales sans identifiant AIFM",
        kind: "document",
        freshness: "fresh",
        provenance: {
          source_kind: "local_repo",
          source_ref: "docs/notes.md",
          observed_at_ms: 1_765_000_000_000,
        },
      },
    ];
    const transport = buildTransport(entries);

    const { unmount } = render(
      <RuntimeContext.Provider value={runtimeWithScribe("https://scribe.ovpt.test")}>
        <KnowledgeSpace transport={transport} />
      </RuntimeContext.Provider>,
    );

    const links = await screen.findAllByTestId("knowledge-scribe-link");
    expect(links).toHaveLength(1);
    expect(links[0]).toHaveAttribute("href", "https://scribe.ovpt.test#doc/doc-finops-2026-q4");
    expect(links[0]).toHaveAttribute("rel", "noopener noreferrer");
    unmount();

    render(
      <RuntimeContext.Provider value={runtimeWithScribe(null)}>
        <KnowledgeSpace transport={transport} />
      </RuntimeContext.Provider>,
    );
    await screen.findByText("Rapport FinOps T4 — Pages CDR");
    expect(screen.queryByTestId("knowledge-scribe-link")).toBeNull();
  });
});
