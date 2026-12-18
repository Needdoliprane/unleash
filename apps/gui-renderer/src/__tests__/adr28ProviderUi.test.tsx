// SPDX-License-Identifier: Apache-2.0

import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { CloudProviderProfileForm } from "../components/CloudProviderProfileForm";
import { LocalProviderProfileForm } from "../components/LocalProviderProfileForm";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import {
  PROVIDER_LABELS,
  placementBadgeLabel,
  profileDetail,
  profilePage,
  tlsBadgeLabel,
} from "../ipc/providerProfileViews";
import { probeReasonLabel } from "../ipc/providerProbePresentation";
import type {
  CommandReceipt,
  GuiCommandInput,
  NativeSecretImportSpec,
  QueryResponse,
} from "../ipc/types";
import { ChatModelPicker } from "../spaces/chat/ChatModelPicker";
import { FixtureTransport } from "../test/fixtureTransport";

const PROFILE_ID = "00000000-0000-4000-8000-000000000501";
const GEN_ID = "00000000-0000-4000-8000-000000000502";

function query(result: unknown): QueryResponse {
  return { request_id: PROFILE_ID, result, watermark: null };
}

function completed(command: GuiCommandInput): CommandReceipt {
  return {
    receipt_id: GEN_ID,
    command_id: command.command_id,
    aggregate_id: command.aggregate_id,
    accepted_at: "2026-12-07T22:00:00Z",
    new_revision: 1,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: GEN_ID, sequence: 1 },
    result_ref: null,
  };
}

describe("ADR-28 — vues et libellés des 20 fournisseurs", () => {
  it("expose les 20 fournisseurs ADR-28, les badges de placement et TLS sans secrets", () => {
    expect(PROVIDER_LABELS.size).toBe(20);
    for (const kind of [
      "openai",
      "anthropic",
      "google_gemini",
      "google_vertex",
      "mistral",
      "openrouter",
      "ollama",
      "lmstudio",
      "llama_cpp",
      "mlx",
      "ramalama",
      "localai",
      "jan",
      "vllm",
      "sglang",
      "tgi",
      "litellm",
      "openai_compatible",
      "anthropic_compatible",
      "aifm_relay",
    ]) {
      expect(PROVIDER_LABELS.get(kind)).toBeTruthy();
    }

    expect(placementBadgeLabel("local_loopback", "local_only")).toBe("Local");
    expect(placementBadgeLabel("self_hosted_private", "approved_remote")).toBe("Auto-hébergé");
    expect(placementBadgeLabel("external_cloud", "approved_remote")).toBe("Cloud");
    expect(
      tlsBadgeLabel({
        caCertFile: "/etc/ssl/ca.pem",
        clientCertFile: "/etc/ssl/c.pem",
        clientKeyFile: "/etc/ssl/c.key",
      }),
    ).toBe("CA privée + mTLS");

    const page = profilePage({
      profiles: [
        {
          profile_id: PROFILE_ID,
          profile_version: 1,
          profile_version_ref: `${PROFILE_ID}@1`,
          provider_kind: "vllm",
          model: "Qwen/Qwen3-32B",
          data_locality: "approved_remote",
          placement_class: "self_hosted_private",
          tls: { ca_cert_file: "/etc/ssl/ca.pem" },
          limits: { max_inflight: 6 },
          extra_headers: { "X-Title": "Unleash" },
          declared_capabilities: ["text", "tools"],
          qualification: "required",
        },
      ],
      next_after_profile_id: null,
    });
    expect(page.profiles[0]).toMatchObject({
      provider: "vllm",
      placementClass: "self_hosted_private",
      tls: { caCertFile: "/etc/ssl/ca.pem", clientCertFile: null, clientKeyFile: null },
      maxInflight: 6,
      extraHeaders: { "X-Title": "Unleash" },
      declaredCapabilities: ["text", "tools"],
    });

    const detail = profileDetail({
      profile_id: PROFILE_ID,
      profile_version: 1,
      profile_version_ref: `${PROFILE_ID}@1`,
      configuration_receipt_id: GEN_ID,
      data_locality: "approved_remote",
      placement_class: "self_hosted_private",
      tls: {
        ca_cert_file: "/etc/ssl/ca.pem",
        client_cert_file: "/etc/ssl/c.pem",
        client_key_file: "/etc/ssl/c.key",
      },
      limits: { max_inflight: 8 },
      qualification: "required",
      observations: [],
    });
    expect(detail.placementClass).toBe("self_hosted_private");
    expect(detail.maxInflight).toBe(8);
    expect(tlsBadgeLabel(detail.tls)).toBe("CA privée + mTLS");

    expect(probeReasonLabel("tls_ca_untrusted")).toContain("CA privé");
    expect(probeReasonLabel("provider_oom")).toContain("OOM");
    expect(probeReasonLabel("provider_authentication_refused")).toContain("401");
    expect(probeReasonLabel("provider_model_unavailable")).toContain("404");
    expect(probeReasonLabel("provider_rate_limited")).toContain("429");
  });
});

describe("ADR-28 — formulaires Cloud / Auto-hébergé et Local", () => {
  it("soumet un profil Google Gemini natif (gemini-neon) avec auth secret_ref et external_cloud", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn();
    const nativeImport = vi.fn((spec: NativeSecretImportSpec) =>
      Promise.resolve({
        state: "completed" as const,
        secret_ref_id: spec.secret_ref_id,
        import_session_id: spec.import_session_id,
        byte_length_accepted: 32,
      }),
    );
    const transport = Object.assign(
      new FixtureTransport({
        queries: {
          GetProviderProfile: ({ payload }) =>
            query({
              profile_id: payload.profile_id,
              profile_version: 1,
              profile_version_ref: `${String(payload.profile_id)}@1`,
              configuration_receipt_id: GEN_ID,
              qualification: "required",
              observations: [],
            }),
        },
        commands: {
          BeginSecretImport: completed,
          SetSecretReference: completed,
          SetProviderProfile: completed,
        },
      }),
      { completeNativeSecretImport: nativeImport },
    );

    render(
      <CloudProviderProfileForm
        transport={transport}
        scope={null}
        onSaved={onSaved}
        suggestedModels={[]}
      />,
    );

    await user.selectOptions(screen.getByLabelText("Fournisseur"), "google_gemini");
    expect(screen.getByLabelText("Adresse du serveur (HTTPS)")).toHaveValue(
      "https://generativelanguage.googleapis.com",
    );
    await user.click(screen.getByRole("button", { name: "gemini-neon" }));

    const date = new Date(Date.now() + 2 * 86_400_000).toISOString().slice(0, 10);
    await user.type(screen.getByLabelText("Tarif d’entrée"), "2,50");
    await user.type(screen.getByLabelText("Tarif de sortie"), "15,00");
    fireEvent.change(screen.getByLabelText("Valables jusqu’au"), { target: { value: date } });
    await user.click(screen.getByRole("button", { name: "Importer la clé et enregistrer" }));

    expect(await screen.findByText("Profil enregistré.")).toBeVisible();
    expect(onSaved).toHaveBeenCalledOnce();
    expect(transport.commands("SetProviderProfile")[0]?.request.payload).toMatchObject({
      provider_kind: "google_gemini",
      dialect: { kind: "google_gemini_native", version: 1 },
      endpoint: "https://generativelanguage.googleapis.com",
      model: "gemini-neon",
      locality: "approved_remote",
      placement_class: "external_cloud",
      limits: { max_inflight: 4 },
    });
  });

  it("soumet un profil vLLM auto-hébergé CA PEM + mTLS sans clé API et avec extra_headers", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn();
    const transport = new FixtureTransport({
      queries: {
        GetProviderProfile: ({ payload }) =>
          query({
            profile_id: payload.profile_id,
            profile_version: 1,
            profile_version_ref: `${String(payload.profile_id)}@1`,
            configuration_receipt_id: GEN_ID,
            qualification: "required",
            observations: [],
          }),
      },
      commands: {
        SetProviderProfile: completed,
      },
    });

    const { container } = render(
      <CloudProviderProfileForm
        transport={transport}
        scope={null}
        onSaved={onSaved}
        suggestedModels={[]}
      />,
    );
    expect(container.querySelector('input[type="password"]')).toBeNull();

    await user.selectOptions(screen.getByLabelText("Fournisseur"), "vllm");
    const endpoint = screen.getByLabelText("Adresse du serveur (HTTPS)");
    await user.clear(endpoint);
    await user.type(endpoint, "https://vllm.ovpt.internal/v1");
    await user.type(screen.getByRole("combobox", { name: "Modèle" }), "Qwen/Qwen3-32B-LoRA");
    await user.tab();

    await user.click(screen.getByText(/Sécurité réseau & TLS privé/));
    const inflight = screen.getByLabelText("Exécutions simultanées");
    await user.clear(inflight);
    await user.type(inflight, "8");
    await user.type(
      screen.getByLabelText("Certificat d’autorité privée (PEM)"),
      "/etc/ssl/certs/ovpt-ca.pem",
    );
    await user.type(
      screen.getByLabelText("Certificat client (TLS mutuel)"),
      "/etc/ssl/certs/client.pem",
    );
    await user.type(
      screen.getByLabelText("Clé privée client (TLS mutuel)"),
      "/etc/ssl/private/client.key",
    );
    await user.type(
      screen.getByLabelText("En-têtes HTTP personnalisés (non secrets)"),
      "X-Title: Unleash-SelfHosted",
    );

    await user.click(screen.getByRole("button", { name: "Enregistrer le profil" }));
    expect(await screen.findByText("Profil enregistré.")).toBeVisible();
    expect(transport.commands("BeginSecretImport")).toHaveLength(0);
    expect(transport.commands("SetProviderProfile")[0]?.request.payload).toMatchObject({
      provider_kind: "vllm",
      dialect: { kind: "openai_chat_completions", version: 1 },
      endpoint: "https://vllm.ovpt.internal/v1",
      model: "Qwen/Qwen3-32B-LoRA",
      locality: "approved_remote",
      placement_class: "self_hosted_private",
      auth: { kind: "none" },
      pricing: { kind: "none_local" },
      limits: { max_inflight: 8 },
      tls: {
        ca_cert_file: "/etc/ssl/certs/ovpt-ca.pem",
        client_cert_file: "/etc/ssl/certs/client.pem",
        client_key_file: "/etc/ssl/private/client.key",
      },
      extra_headers: { "X-Title": "Unleash-SelfHosted" },
    });
  });

  it("soumet un profil local MLX Apple Silicon avec placement local_loopback", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn();
    const transport = new FixtureTransport({
      queries: {
        GetProviderProfile: ({ payload }) =>
          query({
            profile_id: payload.profile_id,
            profile_version: 1,
            profile_version_ref: `${String(payload.profile_id)}@1`,
            configuration_receipt_id: GEN_ID,
            qualification: "required",
            observations: [],
          }),
      },
      commands: {
        SetProviderProfile: completed,
      },
    });

    render(<LocalProviderProfileForm transport={transport} scope={null} onSaved={onSaved} />);

    await user.selectOptions(screen.getByLabelText("Fournisseur"), "mlx");
    expect(screen.getByLabelText("Adresse du serveur")).toHaveValue("http://127.0.0.1:8080/v1");
    await user.type(
      screen.getByRole("combobox", { name: "Modèle" }),
      "mlx-community/Qwen3-8B-4bit",
    );
    await user.tab();
    const inflight = screen.getByLabelText("Exécutions simultanées");
    await user.clear(inflight);
    await user.type(inflight, "2");
    await user.click(screen.getByRole("button", { name: "Enregistrer le profil" }));

    expect(await screen.findByText("Profil enregistré.")).toBeVisible();
    expect(transport.commands("SetProviderProfile")[0]?.request.payload).toMatchObject({
      provider_kind: "mlx",
      dialect: { kind: "openai_chat_completions", version: 1 },
      endpoint: "http://127.0.0.1:8080/v1",
      model: "mlx-community/Qwen3-8B-4bit",
      locality: "local_only",
      placement_class: "local_loopback",
      auth: { kind: "none" },
      pricing: { kind: "none_local" },
      limits: { max_inflight: 2 },
    });
  });
});

describe("ADR-28 — badges de placement, TLS et sondes dans ProviderProfilesPanel et ChatModelPicker", () => {
  it("affiche les badges Auto-hébergé, CA privée + mTLS et les 3 phases de sonde", async () => {
    const user = userEvent.setup();
    const vllmProfile = {
      profile_id: PROFILE_ID,
      profile_version: 1,
      profile_version_ref: `${PROFILE_ID}@1`,
      provider_kind: "vllm",
      model: "Qwen/Qwen3-32B",
      data_locality: "approved_remote",
      placement_class: "self_hosted_private",
      tls: {
        ca_cert_file: "/etc/ssl/certs/ovpt-ca.pem",
        client_cert_file: "/etc/ssl/certs/client.pem",
        client_key_file: "/etc/ssl/private/client.key",
      },
      limits: { max_inflight: 8 },
      declared_capabilities: ["text", "tools"],
      qualification: "required",
    };
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([]),
        GetDaemonStatus: query({ authority_generation: GEN_ID, revision: 1 }),
        ReadSettings: query({ revision: 1, chat_default_profile: null }),
        ListProviderProfiles: query({ profiles: [vllmProfile], next_after_profile_id: null }),
        GetProviderProfile: query({
          ...vllmProfile,
          configuration_receipt_id: GEN_ID,
          configuration_digest: "sha256:abc",
          observations: [],
          latest_probe_outcome: {
            probe_id: GEN_ID,
            phase: "connect",
            state: "ended",
            outcome: "failed",
            reason: "tls_ca_untrusted",
            observed_at_ms: 1796601600000,
          },
        }),
        ReadPolicySummary: query({ provider_probe_mandates: [] }),
      },
    });

    render(<ProviderProfilesPanel transport={transport} />);
    expect(await screen.findByText("Auto-hébergé")).toBeVisible();
    expect(screen.getByText("CA privée + mTLS")).toBeVisible();
    expect(await screen.findByText(/certificat CA privé/)).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Actions pour Qwen/Qwen3-32B" }));
    await user.click(await screen.findByRole("menuitem", { name: "Détails" }));
    expect(
      await screen.findByRole("button", { name: "Choisir un mandat de connexion" }),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Choisir un mandat d’inventaire" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Choisir un mandat de génération" })).toBeVisible();

    render(
      <ChatModelPicker
        transport={transport}
        projectId={null}
        newConversation={false}
        writeLocked={false}
        onConfigureModel={vi.fn()}
        onReference={vi.fn()}
        onSelection={vi.fn()}
      />,
    );
    await user.click(
      await screen.findByRole("button", { name: "Choisir un modèle, Qwen/Qwen3-32B" }),
    );
    const dialog = within(screen.getByRole("dialog", { name: "Choisir un modèle" }));
    expect((await dialog.findAllByText("Auto-hébergé"))[0]).toBeVisible();
    expect(dialog.getByText("CA privée + mTLS")).toBeVisible();
  });
});
