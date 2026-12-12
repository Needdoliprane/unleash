// SPDX-License-Identifier: Apache-2.0

import { useState } from "react";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ModelCostComparisonChart } from "../components/charts/ModelCostComparisonChart";
import { AiLogicAssistButton } from "../components/ui/AiLogicAssistModal";
import { FilterableSelect } from "../components/ui/FilterableSelect";
import { GlobalHealthPill } from "../components/ui/GlobalHealthPill";
import { ModelCombobox } from "../components/ui/ModelCombobox";
import { StructuredDataView, StructuredDetailModal } from "../components/ui/StructuredDetailModal";
import { ProviderSetupWizard } from "../components/wizards/ProviderSetupWizard";
import { RemoteAccessWizard } from "../components/wizards/RemoteAccessWizard";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import { RuntimeContext, type RuntimeContextValue } from "../ipc/runtimeContext";
import type { CommandReceipt, GuiCommandInput } from "../ipc/types";
import type { ProviderProfileRow } from "../ipc/providerProfileViews";
import { FixtureTransport } from "../test/fixtureTransport";
import { buildChatMarkdown, buildWorkflowMarkdown } from "../utils/markdownExport";
import { redactSecretsForAiPrompt } from "../utils/secretRedaction";

function okQuery(result: unknown) {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    result,
  };
}

function okReceipt(input: GuiCommandInput): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000099",
    command_id: input.command_id,
    accepted_at: "2026-12-09T22:00:00Z",
    aggregate_id: input.aggregate_id,
    new_revision: input.expected_revision + 1,
    operation_id: null,
    state: "completed",
    event_cursor: {
      stream_id: "test-stream",
      sequence: 1,
    },
    result_ref: null,
  };
}

function makeRuntime(overrides: Partial<RuntimeContextValue> = {}): RuntimeContextValue {
  return {
    runtimeMode: "tauri",
    remoteSession: null,
    persistentWorkspace: null,
    allowLocalApiKeys: true,
    hasNativeSecretChannel: true,
    hasAifmConfigured: false,
    localOnlyEnforced: false,
    sseConnected: true,
    openProviderWizard: () => {},
    openWorkflowWizard: () => {},
    openQuickModelSwitch: () => {},
    openSecurityGuard: () => {},
    openDiffWorkspace: () => {},
    openTerminalActivity: () => {},
    ...overrides,
  };
}

describe("Wave 2 UX Craft — Sécurité Zero-Secret & Export Markdown", () => {
  it("expurge tous les secrets courants avant envoi à l’assistant IA", () => {
    const raw = [
      "Clé Google: AIzaSyD-EXAMPLEKEY12345678901234567890",
      "Clé OpenAI: sk-proj-1234567890abcdefghijklmnopqrstuvwxyz",
      "Jeton GitHub: ghp_1234567890abcdef1234567890abcdef1234",
      "En-tête: Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.aaa.bbb",
      "Session: Cookie: unleash_session=super-secret-cookie-value-99",
      "URL: https://admin:topsecret@proxy.internal/v1?key=MY_QUERY_SECRET_123",
      "password=MyPassword!2026",
      "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\n-----END PRIVATE KEY-----",
    ].join("\n");

    const result = redactSecretsForAiPrompt(raw);
    expect(result.redactionCount).toBeGreaterThanOrEqual(7);
    expect(result.redacted).not.toContain("AIzaSyD-");
    expect(result.redacted).not.toContain("sk-proj-");
    expect(result.redacted).not.toContain("ghp_1234");
    expect(result.redacted).not.toContain("eyJhbGciOi");
    expect(result.redacted).not.toContain("super-secret-cookie");
    expect(result.redacted).not.toContain("topsecret");
    expect(result.redacted).not.toContain("MY_QUERY_SECRET_123");
    expect(result.redacted).not.toContain("MyPassword!2026");
    expect(result.redacted).not.toContain("BEGIN PRIVATE KEY");
    expect(result.redacted).toMatch(/MASQUÉ/);
  });

  it("génère des exports Markdown propres et expurgés pour Chat et Workflow", () => {
    const chatMd = buildChatMarkdown({
      title: "Revue sécurité",
      projectName: "OVPT",
      modelLabel: "qwen2.5-coder:7b",
      messages: [
        {
          role: "human",
          body: "Vérifie la clé sk-secret-1234567890abcdefghijklmnop",
          createdAt: "2026-12-09T20:00:00Z",
        },
        {
          role: "assistant",
          body: "Aucun secret ne doit être conservé en clair.",
          createdAt: "2026-12-09T20:01:00Z",
        },
      ],
    });
    expect(chatMd).toContain("# Revue sécurité");
    expect(chatMd).toContain("qwen2.5-coder:7b");
    expect(chatMd).not.toContain("sk-secret-1234567890");
    expect(chatMd).toMatch(/MASQUÉ/);

    const wfMd = buildWorkflowMarkdown({
      name: "Audit sécurité",
      description: "Contrôle sécurité",
      modelPolicy: "forbidden",
      steps: [{ id: "scan", label: "Scanner", kind: "action" }],
      sourceJson: '{"schema_version":"unleash.workflow.v1.2","name":"Audit"}',
    });
    expect(wfMd).toContain("# Workflow : Audit sécurité");
    expect(wfMd).toContain("```");
  });
});

describe("Wave 2 UX Craft — FilterableSelect & ModelCombobox", () => {
  it("permet de rechercher et sélectionner une option dans FilterableSelect", async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();

    render(
      <FilterableSelect
        label="Politique d’hébergement"
        value="local"
        onChange={onChange}
        options={[
          { value: "local", label: "Local uniquement", badge: "Local", badgeTone: "success" },
          {
            value: "self_hosted",
            label: "Auto-hébergé privé",
            badge: "Privé",
            badgeTone: "self_hosted",
          },
          { value: "cloud", label: "Cloud externe", badge: "Cloud", badgeTone: "attention" },
        ]}
      />,
    );

    const input = screen.getByRole("combobox", { name: "Politique d’hébergement" });
    await user.clear(input);
    await user.type(input, "Auto-hébergé");
    const option = await screen.findByRole("option", { name: /Auto-hébergé privé/i });
    await user.click(option);
    expect(onChange).toHaveBeenCalledWith("self_hosted");
  });

  it("affiche les modèles détectés en direct, les badges de souveraineté et la saisie personnalisée repliée", async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();

    function ControlledModelCombobox() {
      const [val, setVal] = useState("qwen2.5-coder:7b");
      return (
        <ModelCombobox
          label="Modèle IA"
          value={val}
          onChange={(next) => {
            setVal(next);
            onChange(next);
          }}
          options={[
            { id: "qwen2.5-coder:7b", tier: "local", detectedLive: true, providerLabel: "Ollama" },
            { id: "llama3.2:3b", tier: "local", detectedLive: true, providerLabel: "Ollama" },
          ]}
        />
      );
    }

    render(<ControlledModelCombobox />);

    expect(screen.getByText(/2 modèles détectés/i)).toBeVisible();
    expect(screen.queryByTestId("model-combobox-custom-input")).toBeNull();

    await user.click(screen.getByTestId("model-combobox-custom-toggle"));
    const customInput = screen.getByTestId("model-combobox-custom-input");
    expect(customInput).toBeVisible();
    await user.clear(customInput);
    await user.type(customInput, "mistral-nemo:latest");
    expect(onChange).toHaveBeenLastCalledWith("mistral-nemo:latest");
  });
});

describe("Wave 2 UX Craft — StructuredDetailModal & Zero Raw JSON", () => {
  it("affiche des cartes lisibles et garde la source technique repliée par défaut", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();

    render(
      <StructuredDetailModal
        isOpen
        onClose={onClose}
        title="Verdict du garde de sécurité"
        subtitle="Décision enregistrée pour l’action git.push"
        badges={[{ label: "Validation humaine requise", tone: "attention" }]}
        fields={[
          { label: "Statut", value: "En attente" },
          { label: "Mode", value: "Strict" },
        ]}
        rawData={{ decision: "require_approval", action: "git.push", latency_ms: 14 }}
      />,
    );

    const modal = screen.getByTestId("structured-detail-modal");
    expect(within(modal).getByText("Verdict du garde de sécurité")).toBeVisible();
    expect(within(modal).getByText("En attente")).toBeVisible();

    const toggle = screen.getByTestId("structured-detail-raw-toggle");
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTestId("structured-detail-raw")).toBeNull();

    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByTestId("structured-detail-raw")).toHaveTextContent(/"require_approval"/);

    await user.click(screen.getByTestId("structured-detail-close"));
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("rend un objet arbitraire en vue structurée sans dump JSON brut visible", () => {
    render(
      <StructuredDataView
        title="Plan engagé"
        data={{ mode: "supervised", steps: 4, approved: true }}
      />,
    );
    expect(screen.getByText("Plan engagé")).toBeVisible();
    expect(screen.getByText("supervised")).toBeVisible();
    expect(screen.getByText("Oui")).toBeVisible();
  });
});

describe("Wave 2 UX Craft — Assistant IA Opt-In Sécurisé", () => {
  it("affiche un repli déterministe sans appel modèle quand la politique interdit les modèles", async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    const transport = new FixtureTransport({
      queries: {
        ListProviderProfiles: okQuery({ profiles: [] }),
      },
    });

    render(
      <AiLogicAssistButton
        transport={transport}
        domain="workflow"
        errorSummary="Champ name manquant"
        currentValue='{"steps":[]}'
        modelPolicy="forbidden"
        onApplyProposal={onApply}
      />,
    );

    await user.click(screen.getByTestId("ai-logic-assist-trigger"));
    expect(screen.getByTestId("ai-logic-assist-modal")).toBeVisible();
    expect(screen.getByTestId("ai-logic-assist-fallback")).toBeVisible();
    expect(onApply).not.toHaveBeenCalled();
  });

  it("propose un diff visuel avec expurgation de secrets et n’applique jamais sans confirmation explicite", async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    const transport = new FixtureTransport({
      queries: {
        ListProviderProfiles: okQuery({
          profiles: [
            {
              profile_id: "00000000-0000-4000-8000-000000000b11",
              profile_version: 1,
              profile_version_ref: "provider-profile:p1:1",
              provider_kind: "ollama",
              model: "qwen2.5-coder:7b",
              data_locality: "local_only",
              placement_class: "local_loopback",
              qualification_status: "qualified",
            },
          ],
        }),
      },
    });

    render(
      <AiLogicAssistButton
        transport={transport}
        domain="workflow"
        errorSummary="En-tête schema_version manquant"
        currentValue='{"name":"Audit","note":"AIzaSySecretKey12345678901234567890123","steps":[]}'
        onApplyProposal={onApply}
      />,
    );

    await user.click(screen.getByTestId("ai-logic-assist-trigger"));
    expect(screen.getByText(/secret/i)).toBeVisible();
    expect(await screen.findByTestId("ai-logic-assist-diff")).toBeVisible();
    expect(onApply).not.toHaveBeenCalled();

    await user.click(screen.getByTestId("ai-logic-assist-apply"));
    expect(onApply).toHaveBeenCalledOnce();
    const appliedText = String(onApply.mock.calls[0]?.[0] ?? "");
    expect(appliedText).not.toContain("AIzaSySecretKey");
    expect(appliedText).toContain("unleash.workflow.v1.2");
  });
});

describe("Wave 2 UX Craft — GlobalHealthPill, Wizards & Charts", () => {
  it("affiche la pastille de santé globale et ouvre son popover de diagnostic", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetHealth: okQuery({ status: "healthy", mode: "ready", dead_letter_count: 0 }),
        ReadGuardHealth: okQuery({ guard_mode: "ai_guard_required", health_status: "healthy" }),
        InspectRecovery: okQuery({ items: [] }),
        ListProviderProfiles: okQuery({
          profiles: [
            {
              profile_id: "00000000-0000-4000-8000-000000000b21",
              profile_version: 1,
              profile_version_ref: "provider-profile:p21:1",
              provider_kind: "ollama",
              model: "qwen2.5-coder:7b",
              data_locality: "local_only",
              placement_class: "local_loopback",
              qualification_status: "qualified",
            },
          ],
        }),
      },
    });

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <GlobalHealthPill
          transport={transport}
          connectionState="connected"
          enabled
          refreshSignal={0}
        />
      </RuntimeContext.Provider>,
    );

    await user.click(screen.getByTestId("global-health-pill"));
    expect(await screen.findByTestId("global-health-popover")).toBeVisible();
    expect(screen.getByTestId("global-health-status-unleash")).toBeVisible();
    expect(screen.getByTestId("global-health-status-guard")).toBeVisible();
    expect(screen.getByTestId("global-health-status-models")).toBeVisible();
  });

  it("valide l’URL dans ProviderSetupWizard et détecte les modèles en direct en 1 clic", async () => {
    const user = userEvent.setup();
    const probeId = "00000000-0000-4000-8000-000000000777";
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({
          mode: "ready",
          owner_uid: 1000,
          authority_generation: "00000000-0000-4000-8000-000000000010",
        }),
        ReadPolicySummary: okQuery({ global_policy: { revision: 2 }, provider_probe_mandates: [] }),
        GetProviderProfile: (input) => {
          const payload = input.payload;
          const profileId =
            typeof payload.profile_id === "string"
              ? payload.profile_id
              : "00000000-0000-4000-8000-000000000999";
          const version = typeof payload.profile_version === "number" ? payload.profile_version : 1;
          return okQuery({
            profile_id: profileId,
            profile_version: version,
            profile_version_ref: `provider-profile:${profileId}:${String(version)}`,
            provider_kind: "ollama",
            placement_class: "local_loopback",
            data_locality: "local_only",
            endpoint: "http://127.0.0.1:11434",
            model: "qwen2.5-coder:7b",
            auth_mode: "none",
            qualification: "qualified",
            configuration_digest: "sha256:fixture-wizard-digest",
            configuration_receipt_id: profileId,
            latest_probe_outcome: {
              probe_id: probeId,
              phase: "inventory",
              state: "ended",
              outcome: "succeeded",
              observed_at_ms: Date.now(),
            },
            observations: [
              {
                probe_id: probeId,
                phase: "inventory",
                status: "inventory_observed",
                result_ref: `provider-probe:${probeId}`,
                observed_at_ms: Date.now(),
                inventory: { models: [{ name: "qwen2.5-coder:7b" }, { name: "llama3.2:3b" }] },
              },
            ],
          });
        },
      },
      commands: {
        SetProviderProfile: okReceipt,
        SetPolicy: okReceipt,
        TestProviderProfile: okReceipt,
      },
    });

    const onClose = vi.fn();
    const onSaved = vi.fn();

    render(
      <RuntimeContext.Provider value={makeRuntime()}>
        <ProviderSetupWizard
          isOpen
          onClose={onClose}
          onSaved={onSaved}
          transport={transport}
          scope={null}
        />
      </RuntimeContext.Provider>,
    );

    expect(screen.getByTestId("provider-wizard-step-1")).toBeVisible();
    await user.click(screen.getByTestId("provider-preset-ollama"));
    await user.click(screen.getByTestId("provider-wizard-next"));
    expect(screen.getByTestId("provider-wizard-step-2")).toBeVisible();

    const endpointInput = screen.getByTestId("provider-wizard-endpoint");
    await user.clear(endpointInput);
    await user.type(endpointInput, "not-a-valid-url");
    await user.click(screen.getByTestId("provider-wizard-test-detect"));
    expect(await screen.findByRole("alert")).toBeVisible();

    await user.clear(endpointInput);
    await user.type(endpointInput, "http://127.0.0.1:11434");
    await user.clear(screen.getByTestId("provider-wizard-name"));
    await user.type(screen.getByTestId("provider-wizard-name"), "Ollama Test");
    await user.click(screen.getByTestId("provider-wizard-test-detect"));

    expect(await screen.findByTestId("provider-wizard-step-3")).toBeVisible();
    const policyCall = transport.commands("SetPolicy")[0];
    expect(policyCall?.request.payload).toMatchObject({
      provider_probe_mandate: {
        kind: "issue",
        principal_id: "uid:1000",
      },
    });

    await user.click(screen.getByTestId("provider-wizard-save"));
    await waitFor(() => {
      expect(onSaved).toHaveBeenCalledOnce();
    });
  });

  it("crée un brouillon de workflow depuis un modèle prêt à l’emploi", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery({
          projects: [{ project_id: "00000000-0000-4000-8000-000000000a01", name: "Projet OVPT" }],
        }),
      },
      commands: {
        CreateWorkflowDraft: okReceipt,
        ValidateWorkflowDraft: okReceipt,
      },
    });
    const onCreated = vi.fn();

    render(
      <WorkflowCreationWizard
        isOpen
        onClose={vi.fn()}
        onCreated={onCreated}
        transport={transport}
        initialProjectId="00000000-0000-4000-8000-000000000a01"
      />,
    );

    await user.click(screen.getByTestId("workflow-template-security-audit"));
    await user.click(screen.getByTestId("workflow-wizard-next"));
    await user.click(screen.getByTestId("workflow-wizard-save"));

    await waitFor(() => {
      expect(onCreated).toHaveBeenCalledOnce();
    });
    expect(transport.commands("CreateWorkflowDraft").length).toBeGreaterThanOrEqual(1);
    expect(transport.commands("ValidateWorkflowDraft").length).toBe(1);
    const sourceObj = transport.commands("CreateWorkflowDraft")[0]?.request.payload.source as
      { text?: unknown } | undefined;
    const createdText = typeof sourceObj?.text === "string" ? sourceObj.text : "";
    const parsedDraft = JSON.parse(createdText) as {
      model_policy?: string;
      budget?: { max_concurrent_action_executions?: number; max_llm_calls?: number };
    };
    expect(parsedDraft.model_policy).toBe("forbidden");
    expect(parsedDraft.budget?.max_concurrent_action_executions).toBe(0);
    expect(parsedDraft.budget?.max_llm_calls).toBe(0);
  });

  it("adapte RemoteAccessWizard au contexte web distant vs bureau natif", async () => {
    const user = userEvent.setup();
    const webCtx = makeRuntime({
      runtimeMode: "web",
      remoteSession: {
        auth_mode: "password",
        authenticated: true,
        actor_label: "Louis",
        display_name: "Louis",
        csrf_token: null,
        unauthenticated_remote_warning: false,
        remote_mode: true,
        secure_context_required_for_clipboard: false,
        capabilities: {
          secret_write_only: true,
          remote_oauth: false,
        },
      },
      hasNativeSecretChannel: false,
      sseConnected: true,
    });

    const { rerender } = render(
      <RuntimeContext.Provider value={webCtx}>
        <RemoteAccessWizard />
      </RuntimeContext.Provider>,
    );
    expect(screen.getByTestId("remote-access-wizard")).toHaveTextContent(/Accès distant/i);

    rerender(
      <RuntimeContext.Provider value={makeRuntime({ runtimeMode: "tauri" })}>
        <RemoteAccessWizard />
      </RuntimeContext.Provider>,
    );
    expect(screen.getByTestId("remote-access-wizard")).toHaveTextContent(/Application bureau/i);
    await user.click(screen.getByRole("button", { name: /Guide d’appairage/i }));
    expect(screen.getByTestId("remote-access-wizard")).toHaveTextContent(/unleash web serve/i);
  });

  it("affiche le graphique comparatif des coûts de modèles", () => {
    const sampleProfiles: readonly ProviderProfileRow[] = [
      {
        id: "p1",
        version: 1,
        reference: "provider-profile:p1:1",
        provider: "ollama",
        model: "qwen2.5-coder:7b",
        dataLocality: "local_only",
        placementClass: "local_loopback",
        tls: null,
        maxInflight: 2,
        extraHeaders: {},
        declaredCapabilities: [],
        qualification: "qualified",
        subjectStatus: null,
      },
      {
        id: "p2",
        version: 1,
        reference: "provider-profile:p2:1",
        provider: "google_gemini",
        model: "gemini-2.5-flash",
        dataLocality: "approved_remote",
        placementClass: "external_cloud",
        tls: null,
        maxInflight: 4,
        extraHeaders: {},
        declaredCapabilities: [],
        qualification: "qualified",
        subjectStatus: null,
      },
    ];
    render(<ModelCostComparisonChart profiles={sampleProfiles} />);
    expect(screen.getByTestId("model-cost-chart")).toBeVisible();

    const localOnlyProfiles = sampleProfiles.slice(0, 1);
    const { container } = render(<ModelCostComparisonChart profiles={localOnlyProfiles} />);
    expect(container).toHaveTextContent(/0,00 \$/);
    expect(container).toHaveTextContent(/en local vs modèles cloud de référence/i);
  });
});
