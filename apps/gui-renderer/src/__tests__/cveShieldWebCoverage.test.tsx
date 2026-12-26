// SPDX-License-Identifier: Apache-2.0
/**
 * Targeted Web branch-coverage tests for CVE-Shield (M296 / Mandate 303 §C).
 * Covers high-branch security/UI surfaces: AiLogicAssistModal, ModelCombobox,
 * StructuredDetailModal/StructuredDataView, markdownExport, secretRedaction,
 * civilDay, and tauriBridge Markdown/URL sanitization.
 */
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { AiLogicAssistButton, AiLogicAssistModal } from "../components/ui/AiLogicAssistModal";
import { ModelCombobox, type ModelComboboxOption } from "../components/ui/ModelCombobox";
import {
  computeSimpleLineDiff,
  extractStructuredFields,
  StructuredDataView,
  StructuredDetailModal,
} from "../components/ui/StructuredDetailModal";
import { ToastProvider } from "../components/ui/ToastProvider";
import { buildSafeFallbackMarkdownAst, sanitizeHttpUrl } from "../ipc/tauriBridge";
import { FixtureTransport } from "../test/fixtureTransport";
import { civilDayIndex } from "../utils/civilDay";
import {
  buildChatMarkdown,
  buildWorkflowMarkdown,
  sanitizeFilenameSegment,
} from "../utils/markdownExport";
import { redactSecretsForAiPrompt } from "../utils/secretRedaction";

function makeProfileResult(profiles: readonly Record<string, unknown>[]): {
  readonly request_id: string;
  readonly result: unknown;
} {
  return {
    request_id: "00000000-0000-4000-8000-00000000c001",
    result: { profiles, next_after_profile_id: null },
  };
}

describe("CVE-Shield Web coverage — secretRedaction, markdownExport & civilDay", () => {
  it("redacts every sensitive secret category before AI prompts or exports", () => {
    const raw = [
      "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQ==\n-----END PRIVATE KEY-----",
      "google=AIzaSyA1234567890abcdefghijk",
      "openai=sk-proj-abcdefghijklmnopqrstuvwxyz1234",
      "gh=ghp_1234567890abcdefghijklmnop",
      "Authorization: Bearer supersecrettokenvalue12345",
      "Set-Cookie: unleash_session=sess12345; HttpOnly",
      "https://api.test/v1?api_key=leaked123&ok=1",
      "https://alice:topsecret@vault.test/data",
      "client_secret=mysecretvalue123",
    ].join("\n");

    const res = redactSecretsForAiPrompt(raw);
    expect(res.redactionCount).toBeGreaterThanOrEqual(8);
    expect(res.categories.length).toBeGreaterThanOrEqual(6);
    expect(res.redacted).not.toContain("MIIEvQIBADAN");
    expect(res.redacted).not.toContain("AIzaSyA");
    expect(res.redacted).not.toContain("sk-proj-");
    expect(res.redacted).not.toContain("ghp_12345");
    expect(res.redacted).not.toContain("supersecrettokenvalue");
    expect(res.redacted).not.toContain("topsecret");
    expect(res.redacted).not.toContain("mysecretvalue123");

    // Clean text returns 0 redactions
    const clean = redactSecretsForAiPrompt("Bonjour, aucun secret ici.");
    expect(clean.redactionCount).toBe(0);
    expect(clean.categories).toEqual([]);
  });

  it("exports chat and workflow Markdown with secret redaction, fallback labels, and civilDayIndex", () => {
    expect(sanitizeFilenameSegment("Été 2026 / Audit #1!", "fallback")).toBe("ete-2026-audit-1");
    expect(sanitizeFilenameSegment("!!!", "fallback")).toBe("fallback");

    const emptyChat = buildChatMarkdown({ title: "  ", messages: [] });
    expect(emptyChat).toContain("# Conversation OVPT Unleash");
    expect(emptyChat).toContain("Aucun message enregistré");

    const fullChat = buildChatMarkdown({
      title: "Audit CVE",
      projectName: "Unleash",
      modelLabel: "gpt-6-luna",
      messages: [
        { role: "user", body: "Clé sk-live-abcdefghijklmnopqrstuv", createdAt: 1_760_000_000_000 },
        { role: "assistant", body: "Réponse", model: "gpt-6-luna", createdAt: "not-a-date" },
        { role: "assistant", body: "Sans modèle", createdAt: null },
        { role: "system", body: "Note système" },
      ],
    });
    expect(fullChat).toContain("Assistant (gpt-6-luna)");
    expect(fullChat).toContain("Système");
    expect(fullChat).toContain("[CLÉ_API_MASQUÉE]");
    expect(fullChat).not.toContain("sk-live-");

    const wfForbidden = buildWorkflowMarkdown({
      name: "  ",
      description: "Desc avec token=secret123456",
      modelPolicy: "forbidden",
      steps: [],
      sourceJson: '{"a":1}',
    });
    expect(wfForbidden).toContain("Workflow sans titre");
    expect(wfForbidden).toContain("Sans appel IA");
    expect(wfForbidden).toContain("Aucune étape structurée");

    const wfLocal = buildWorkflowMarkdown({
      name: "Revue locale",
      modelPolicy: "local_only",
      steps: [
        { id: "s1", label: "Collecte", kind: "action", detail: "Lecture locale" },
        { id: "s2", label: "Synthèse", kind: "action", detail: null },
      ],
      sourceJson: null,
    });
    expect(wfLocal).toContain("Modèle local uniquement");
    expect(wfLocal).toContain("Collecte");

    const wfAllowed = buildWorkflowMarkdown({
      name: "Revue bornée",
      modelPolicy: "allowed_bounded",
      steps: [{ id: "s1", label: "Check", kind: "action" }],
    });
    expect(wfAllowed).toContain("Modèle autorisé sous budget borné");

    const d1 = civilDayIndex(Date.UTC(2026, 5, 10, 12, 0, 0));
    const d2 = civilDayIndex(Date.UTC(2026, 5, 11, 12, 0, 0));
    expect(d2 - d1).toBe(1);
  });
});

describe("CVE-Shield Web coverage — StructuredDetailModal, StructuredDataView & diff", () => {
  it("extracts structured fields across scalars, arrays, nested objects, and machine IDs", () => {
    expect(extractStructuredFields(null)).toEqual([]);
    expect(extractStructuredFields("plain text")).toEqual([
      { label: "Valeur", value: "plain text" },
    ]);
    expect(extractStructuredFields([1, true, false, "", null])).toHaveLength(4);

    const longText = "x".repeat(160);
    const uuid = "00000000-0000-4000-8000-000000000123";
    const complex = {
      status: "ready",
      custom_key: longText,
      secret_id: uuid,
      empty_str: "   ",
      small_list: ["a", "b"],
      big_list: [1, 2, 3, 4, 5, 6],
      nested: { phase: "run", inner_uuid: uuid },
      huge_obj: { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7 },
    };

    const hiddenIds = extractStructuredFields(complex, 14, false);
    expect(hiddenIds.some((f) => f.label === "Statut" && f.value === "ready")).toBe(true);
    expect(hiddenIds.some((f) => String(f.value).endsWith("…"))).toBe(true);
    expect(hiddenIds.some((f) => f.value === uuid)).toBe(false);
    expect(hiddenIds.some((f) => f.value === "6 éléments")).toBe(true);
    expect(hiddenIds.some((f) => f.value === "7 propriétés")).toBe(true);

    const shownIds = extractStructuredFields(complex, 20, true);
    expect(shownIds.some((f) => f.value === uuid && f.mono === true)).toBe(true);

    const diffRows = computeSimpleLineDiff("a\nb\nc\nd", "a\nx\nc\ne\nd");
    expect(diffRows.some((r) => r.kind === "same" && r.line === "a")).toBe(true);
    expect(diffRows.some((r) => r.kind === "remove" && r.line === "b")).toBe(true);
    expect(diffRows.some((r) => r.kind === "add" && r.line === "x")).toBe(true);
  });

  it("renders StructuredDetailModal, toggles raw source, and handles clipboard success & failure", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();

    const { rerender } = render(
      <ToastProvider>
        <StructuredDetailModal isOpen={false} onClose={onClose} title="Fermée" />
      </ToastProvider>,
    );
    expect(screen.queryByTestId("structured-detail-modal")).not.toBeInTheDocument();

    // Clipboard available path
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    rerender(
      <ToastProvider>
        <StructuredDetailModal
          isOpen
          onClose={onClose}
          title="Détail sécurité"
          subtitle="Inspection CVE"
          badges={[
            { label: "OK", tone: "success" },
            { label: "Attention", tone: "attention" },
            { label: "Critique", tone: "danger" },
            { label: "Neutre" },
          ]}
          fields={[
            { label: "Actif", value: true },
            { label: "Désactivé", value: false },
            { label: "Horodatage", value: null, timestamp: "2026-12-26T00:00:00Z" },
            { label: "Ignoré", value: "" },
          ]}
          timeline={[
            {
              id: "t1",
              title: "Étape 1",
              detail: "Vérifiée",
              timestamp: "2026-12-26T00:00:00Z",
              tone: "success",
            },
            { id: "t2", title: "Étape 2" },
          ]}
          diff={{ before: "old", after: "new", beforeLabel: "Initial", afterLabel: "Corrigé" }}
          rawData={{ status: "ok", count: 2 }}
        />
      </ToastProvider>,
    );

    expect(screen.getByTestId("structured-detail-modal")).toBeInTheDocument();
    await user.click(screen.getByTestId("structured-detail-copy"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledTimes(1);
    });

    // Toggle raw technical source open & closed
    const rawToggle = screen.getByTestId("structured-detail-raw-toggle");
    await user.click(rawToggle);
    expect(screen.getByTestId("structured-detail-raw")).toBeInTheDocument();
    await user.click(rawToggle);
    expect(screen.queryByTestId("structured-detail-raw")).not.toBeInTheDocument();

    await user.click(screen.getByTestId("structured-detail-close"));
    expect(onClose).toHaveBeenCalledTimes(1);

    // Compact StructuredDataView with unavailable clipboard
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: undefined,
    });
    render(
      <ToastProvider>
        <StructuredDataView
          compact
          title="Compact"
          fields={[{ label: "Clef", value: "Val" }]}
          copyTestId="compact-copy"
        />
      </ToastProvider>,
    );
    await user.click(screen.getByTestId("compact-copy"));
    expect(screen.getByText(/Copie indisponible/i)).toBeInTheDocument();
  });
});

describe("CVE-Shield Web coverage — ModelCombobox", () => {
  it("deduplicates options, filters by sovereignty/capabilities, selects item, and supports custom ID", async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    const options: ModelComboboxOption[] = [
      {
        id: "llama3.2:3b",
        label: "Llama 3.2 3B",
        providerLabel: "Ollama",
        tier: "local",
        detectedLive: true,
        format: "gguf",
        quantization: "Q4_K_M",
        statusLabel: "Prêt",
        capabilities: ["tools", "vision", "reasoning"],
      },
      // Duplicate static entry should lose to detectedLive above
      { id: "llama3.2:3b", tier: "local", detectedLive: false },
      {
        id: "qwen2.5-coder",
        providerLabel: "vLLM",
        tier: "self_hosted",
        detectedLive: true,
      },
      {
        id: "gpt-6-luna",
        label: "GPT-6 Luna",
        providerLabel: "OpenAI",
        tier: "cloud",
        detectedLive: false,
      },
    ];

    const { rerender } = render(
      <ModelCombobox
        value=""
        onChange={onChange}
        options={options}
        description="Choisissez un modèle"
        required
        className="custom-mc"
      />,
    );

    expect(screen.getByText(/2 modèles détectés/i)).toBeInTheDocument();
    const search = screen.getByTestId("model-combobox-search");
    await user.click(search);
    await user.type(search, "Llama");
    const opt = await screen.findByRole("option", { name: /Llama 3\.2 3B/i });
    await user.click(opt);
    expect(onChange).toHaveBeenCalledWith("llama3.2:3b");

    // Toggle custom model ID drawer
    const customToggle = screen.getByTestId("model-combobox-custom-toggle");
    await user.click(customToggle);
    expect(customToggle).toHaveAttribute("aria-expanded", "true");

    // Empty loading state & single detected model
    rerender(
      <ModelCombobox
        value="gpt-6-luna"
        onChange={onChange}
        options={[]}
        loading
        allowCustomId={false}
      />,
    );
    await user.click(screen.getByTestId("model-combobox-search"));
    expect(await screen.findByText(/Détection des modèles en cours/i)).toBeInTheDocument();
  });
});

describe("CVE-Shield Web coverage — AiLogicAssistModal & Button", () => {
  it("covers deterministic local fixes for workflow (missing fields, forbidden budget, bad pointer, syntax error), provider, guard, and automation", async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    const onConfigureModel = vi.fn();
    const emptyTransport = new FixtureTransport({
      queries: {
        ListProviderProfiles: makeProfileResult([]),
      },
    });

    // 1. Trigger via AiLogicAssistButton (compact) with malformed workflow JSON
    const { unmount } = render(
      <AiLogicAssistButton
        transport={emptyTransport}
        domain="workflow"
        errorSummary="JSON invalide."
        currentValue="{bad json with sk-live-abcdefghijklmnopqrstuv"
        modelPolicy="local_only"
        compact
        onApplyProposal={onApply}
        onConfigureModel={onConfigureModel}
      />,
    );
    await user.click(screen.getByTestId("ai-logic-assist-trigger"));
    expect(await screen.findByTestId("ai-logic-assist-modal")).toBeInTheDocument();
    expect(screen.getByText(/élément sensible masqué/i)).toBeInTheDocument();
    expect(screen.getByText(/modèles locaux/i)).toBeInTheDocument();
    await user.click(screen.getByTestId("ai-logic-assist-apply"));
    expect(onApply).toHaveBeenCalledTimes(1);
    expect(onApply.mock.calls[0]?.[0]).toContain("unleash.workflow.v1.2");
    unmount();

    // 2. Workflow JSON with forbidden policy + non-zero llm budget + bad completion pointer
    const { rerender } = render(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={emptyTransport}
        domain="workflow"
        errorSummary="Budget incompatible"
        currentValue={JSON.stringify({
          model_policy: "forbidden",
          budget: { max_llm_calls: 3, max_output_tokens: 100 },
          completion: { success_when: { op: "exists", path: "results/root/status" } },
        })}
        modelPolicy="forbidden"
        onApplyProposal={onApply}
      />,
    );
    expect(screen.getByText(/Assistance IA externe désactivée/i)).toBeInTheDocument();
    expect(screen.getByText(/mise à zéro des appels/i)).toBeInTheDocument();
    expect(screen.getByText(/pointeur JSON/i)).toBeInTheDocument();

    // 3. Provider URL cleanup + guard optional vs strict + automation
    rerender(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={emptyTransport}
        domain="provider"
        errorSummary="404 endpoint"
        currentValue="http://127.0.0.1:11434/api/chat?key=secret"
        onConfigureModel={onConfigureModel}
      />,
    );
    expect(screen.getByText(/La sonde fournisseur a échoué/i)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Configurer un modèle IA/i }));
    expect(onConfigureModel).toHaveBeenCalledTimes(1);

    rerender(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={emptyTransport}
        domain="guard"
        errorSummary="Repli manquant"
        currentValue="guard_optional"
      />,
    );
    expect(screen.getByText(/Incohérence dans la règle de protection/i)).toBeInTheDocument();

    rerender(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={emptyTransport}
        domain="automation"
        errorSummary="Paramètre invalide"
        currentValue="auto-config"
      />,
    );
    expect(screen.getByText(/Erreur détectée dans l’automatisation/i)).toBeInTheDocument();
  });

  it("runs opt-in AI analysis across success, blocked receipt, and transport error paths", async () => {
    const user = userEvent.setup();
    const okTransport = new FixtureTransport({
      queries: {
        ListProviderProfiles: makeProfileResult([
          {
            profile_id: "p-openai",
            profile_version: 1,
            profile_version_ref: "p-openai@1",
            provider_kind: "openai",
            model: "gpt-6-luna",
            placement_class: "external_cloud",
            data_locality: "approved_remote",
            qualification: "qualified",
          },
          {
            profile_id: "p-ollama",
            profile_version: 1,
            profile_version_ref: "p-ollama@1",
            provider_kind: "ollama",
            model: "llama3.2",
            placement_class: "local_loopback",
            data_locality: "local_only",
            qualification: "ready",
          },
        ]),
        GetConversation: {
          request_id: "00000000-0000-4000-8000-00000000c002",
          result: {
            conversation: {
              conversation_id: "c1",
              state: "active",
              revision: 1,
              created_at_ms: 1_760_000_000_000,
              updated_at_ms: 1_760_000_001_000,
            },
            messages: [
              {
                message_id: "m-reply",
                author: "assistant",
                body: "Explication IA concise.",
                created_at_ms: 1_760_000_001_000,
                attachments: [],
              },
            ],
            assistant_turns: [
              {
                turn_id: "t1",
                message_id: "m-user",
                response_message_id: "m-reply",
                invocation_id: "inv-1",
                state: "completed",
                profile_id: "p-openai",
                profile_version: 1,
                model_id: "gpt-6-luna",
                data_locality: "approved_remote",
              },
            ],
            next_cursor: null,
          },
        },
      },
      commands: {
        SendHumanMessage: {
          command_id: "00000000-0000-4000-8000-00000000c003",
          receipt_id: "00000000-0000-4000-8000-00000000r003",
          accepted_at: "2026-12-26T00:00:00Z",
          aggregate_id: "00000000-0000-4000-8000-000000000201",
          new_revision: 1,
          operation_id: null,
          state: "completed",
          event_cursor: { stream_id: "00000000-0000-4000-8000-000000000001", sequence: 1 },
          result_ref: null,
        },
      },
    });

    const { rerender } = render(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={okTransport}
        projectId="00000000-0000-4000-8000-000000000201"
        domain="workflow"
        errorSummary="Champ manquant"
        currentValue="{}"
      />,
    );

    const analyzeBtn = await screen.findByRole("button", { name: /Analyser avec l’IA/i });
    await user.click(analyzeBtn);
    expect(await screen.findByText(/Explication IA concise/i)).toBeInTheDocument();

    // Blocked receipt falls back to deterministic local diagnosis
    const blockedTransport = new FixtureTransport({
      queries: {
        ListProviderProfiles: makeProfileResult([
          {
            profile_id: "p-ant",
            profile_version: 1,
            profile_version_ref: "p-ant@1",
            provider_kind: "anthropic",
            model: "claude-haiku-5-5",
            placement_class: "external_cloud",
            data_locality: "approved_remote",
            qualification: "qualified",
          },
        ]),
      },
      commands: {
        SendHumanMessage: {
          command_id: "00000000-0000-4000-8000-00000000c004",
          receipt_id: "00000000-0000-4000-8000-00000000r004",
          accepted_at: "2026-12-26T00:00:00Z",
          aggregate_id: "00000000-0000-4000-8000-000000000201",
          new_revision: 1,
          operation_id: null,
          state: "blocked",
          event_cursor: { stream_id: "00000000-0000-4000-8000-000000000001", sequence: 2 },
          result_ref: null,
        },
      },
    });
    rerender(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={blockedTransport}
        domain="guard"
        errorSummary="Refusé"
        currentValue="strict"
      />,
    );
    await user.click(await screen.findByRole("button", { name: /Analyser avec l’IA/i }));
    expect(await screen.findByText(/a bloqué l’appel au modèle/i)).toBeInTheDocument();

    // Network/command error falls back cleanly
    const errTransport = new FixtureTransport({
      queries: {
        ListProviderProfiles: makeProfileResult([
          {
            profile_id: "p-gem",
            profile_version: 1,
            profile_version_ref: "p-gem@1",
            provider_kind: "google_gemini",
            model: "gemini-flash",
            placement_class: "external_cloud",
            data_locality: "approved_remote",
            qualification: "qualified",
          },
        ]),
      },
      commands: {
        SendHumanMessage: () => Promise.reject(new Error("offline")),
      },
    });
    rerender(
      <AiLogicAssistModal
        isOpen
        onClose={vi.fn()}
        transport={errTransport}
        domain="provider"
        errorSummary="Timeout"
        currentValue="http://127.0.0.1:11434/chat/completions"
      />,
    );
    await user.click(await screen.findByRole("button", { name: /Analyser avec l’IA/i }));
    expect(await screen.findByText(/n’est pas joignable pour l’instant/i)).toBeInTheDocument();
  });

  it("exercises tauriBridge fallback Markdown AST edge branches", () => {
    const ast = buildSafeFallbackMarkdownAst(
      [
        "```",
        "plain code block",
        "```",
        "",
        "## Titre avec [lien](https://example.test) et [mal](vbscript:1)",
        "- Item",
        "> Quote",
        "Paragraphe normal",
        "```ts",
        "unclosed code",
      ].join("\n"),
    );
    expect(ast.blocked_url_count).toBe(1);
    expect(ast.blocks.length).toBeGreaterThanOrEqual(5);
    expect(sanitizeHttpUrl("   ")).toBeNull();
    expect(sanitizeHttpUrl("not a url")).toBeNull();
    expect(sanitizeHttpUrl("ftp://files.example/a")).toBeNull();
  });
});
