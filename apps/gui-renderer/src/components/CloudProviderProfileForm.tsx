// SPDX-License-Identifier: Apache-2.0

import { useId, useRef, useState, type SubmitEvent } from "react";
import { Button } from "react-aria-components";
import type { GuiCommandInput, NativeSecretImportState, TransportAdapter } from "../ipc/types";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { usdToMicros } from "../ipc/usdAmount";
import { newUuid } from "../ipc/uuid";
import { decodeRecordList } from "../spaces/shared";
import { SmartField } from "./SmartField";
import {
  DEFAULT_PROVIDER_LIMITS,
  ProfileCreationFeedback,
  isEndpointWithoutCredentials,
  useProfileCreation,
} from "./profileCreation";

type RemotePlacement = "external_cloud" | "self_hosted_private";
type AuthMode = "secret_ref" | "none";
type PricingMode = "user_declared" | "none_local";

type RemoteProviderPreset = {
  readonly kind: string;
  readonly name: string;
  readonly dialect: string;
  readonly endpoint: string;
  readonly defaultPlacement: RemotePlacement;
  readonly supportsSelfHosted: boolean;
  readonly defaultMaxInflight: number;
  readonly suggestedModels: readonly string[];
};

const PROVIDERS: readonly RemoteProviderPreset[] = [
  {
    kind: "openai",
    name: "OpenAI",
    dialect: "openai_responses",
    endpoint: "https://api.openai.com/v1",
    defaultPlacement: "external_cloud",
    supportsSelfHosted: false,
    defaultMaxInflight: 4,
    suggestedModels: ["gpt-6.1-sol", "gpt-6-luna", "gpt-5.4", "gpt-5-mini"],
  },
  {
    kind: "anthropic",
    name: "Anthropic",
    dialect: "anthropic_messages",
    endpoint: "https://api.anthropic.com/v1",
    defaultPlacement: "external_cloud",
    supportsSelfHosted: false,
    defaultMaxInflight: 4,
    suggestedModels: ["claude-fable-5-2", "claude-sonnet-5-0", "claude-haiku-5-5"],
  },
  {
    kind: "google_gemini",
    name: "Google Gemini",
    dialect: "google_gemini_native",
    endpoint: "https://generativelanguage.googleapis.com",
    defaultPlacement: "external_cloud",
    supportsSelfHosted: false,
    defaultMaxInflight: 4,
    suggestedModels: [
      "gemini-neon",
      "gemini-carbon",
      "gemini-2.5-pro",
      "gemini-2.5-flash",
      "gemini-2.5-flash-lite",
      "gemini-3-pro-preview",
      "gemini-3-flash-preview",
    ],
  },
  {
    kind: "google_vertex",
    name: "Google Vertex AI",
    dialect: "google_gemini_native",
    endpoint:
      "https://europe-west4-aiplatform.googleapis.com/v1/projects/PROJECT/locations/europe-west4/publishers/google",
    defaultPlacement: "external_cloud",
    supportsSelfHosted: false,
    defaultMaxInflight: 4,
    suggestedModels: [
      "gemini-neon",
      "gemini-carbon",
      "gemini-2.5-pro",
      "gemini-2.5-flash",
      "gemini-2.5-flash-lite",
    ],
  },
  {
    kind: "mistral",
    name: "Mistral AI",
    dialect: "openai_chat_completions",
    endpoint: "https://api.mistral.ai/v1",
    defaultPlacement: "external_cloud",
    supportsSelfHosted: false,
    defaultMaxInflight: 4,
    suggestedModels: ["mistral-large-latest", "devstral-medium-latest", "mistral-small-latest"],
  },
  {
    kind: "openrouter",
    name: "OpenRouter",
    dialect: "openai_chat_completions",
    endpoint: "https://openrouter.ai/api/v1",
    defaultPlacement: "external_cloud",
    supportsSelfHosted: false,
    defaultMaxInflight: 4,
    suggestedModels: [
      "openrouter/free",
      "meta-llama/llama-3.3-70b-instruct:free",
      "google/gemma-3-27b-it:free",
      "qwen/qwen3-coder:free",
    ],
  },
  {
    kind: "vllm",
    name: "vLLM (auto-hébergé)",
    dialect: "openai_chat_completions",
    endpoint: "https://vllm.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 4,
    suggestedModels: ["Qwen/Qwen3-32B", "meta-llama/Llama-3.3-70B-Instruct"],
  },
  {
    kind: "sglang",
    name: "SGLang (auto-hébergé)",
    dialect: "openai_chat_completions",
    endpoint: "https://sglang.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 4,
    suggestedModels: ["Qwen/Qwen3-32B"],
  },
  {
    kind: "tgi",
    name: "Hugging Face TGI (auto-hébergé)",
    dialect: "openai_chat_completions",
    endpoint: "https://tgi.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 4,
    suggestedModels: ["tgi"],
  },
  {
    kind: "litellm",
    name: "LiteLLM Proxy (auto-hébergé)",
    dialect: "openai_chat_completions",
    endpoint: "https://litellm.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 4,
    suggestedModels: ["gemini-2.5-flash", "gpt-6-luna"],
  },
  {
    kind: "openai_compatible",
    name: "Compatible OpenAI (passerelle / Foundry)",
    dialect: "openai_chat_completions",
    endpoint: "https://llm.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 2,
    suggestedModels: ["custom-model"],
  },
  {
    kind: "anthropic_compatible",
    name: "Compatible Anthropic Messages (proxy privé)",
    dialect: "anthropic_messages",
    endpoint: "https://anthropic-proxy.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 2,
    suggestedModels: ["claude-sonnet-5-0"],
  },
  {
    kind: "aifm_relay",
    name: "Relais d’entreprise managé",
    dialect: "openai_chat_completions",
    endpoint: "https://relay.internal/v1",
    defaultPlacement: "self_hosted_private",
    supportsSelfHosted: true,
    defaultMaxInflight: 2,
    suggestedModels: ["managed-default"],
  },
];

const INITIAL_PROVIDER: RemoteProviderPreset = PROVIDERS[0] as RemoteProviderPreset;

const FORBIDDEN_HEADER_NAMES = new Set([
  "authorization",
  "proxy-authorization",
  "cookie",
  "set-cookie",
  "x-api-key",
  "x-goog-api-key",
  "api-key",
  "x-auth-token",
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
]);

function parseExtraHeadersInput(raw: string): { headers: Record<string, string>; error?: string } {
  const headers: Record<string, string> = {};
  const lines = raw
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (lines.length > 16) {
    return { headers, error: "Au plus 16 en-têtes HTTP non-secrets sont autorisés." };
  }
  for (const line of lines) {
    const colon = line.indexOf(":");
    if (colon <= 0) {
      return {
        headers,
        error: "Chaque en-tête doit suivre le format « Nom: Valeur » (un par ligne).",
      };
    }
    const name = line.slice(0, colon).trim();
    const value = line.slice(colon + 1).trim();
    const lower = name.toLowerCase();
    if (
      !/^[A-Za-z0-9_.-]{1,64}$/u.test(name) ||
      FORBIDDEN_HEADER_NAMES.has(lower) ||
      lower.includes("secret") ||
      lower.includes("token") ||
      lower.includes("api-key") ||
      lower.includes("apikey") ||
      lower.includes("password")
    ) {
      return {
        headers,
        error: `En-tête refusé (« ${name} ») : les secrets et jetons d’authentification doivent passer par le coffre sécurisé.`,
      };
    }
    if (value.length === 0 || value.length > 512) {
      return {
        headers,
        error: `Valeur invalide pour l’en-tête « ${name} ».`,
      };
    }
    headers[name] = value;
  }
  return { headers };
}

const IMPORT_ERRORS: Record<Exclude<NativeSecretImportState, "completed">, string> = {
  cancelled: "Import de la clé annulé.",
  no_interactive_channel: "Ouvrez Unleash sur le bureau pour importer la clé API.",
  empty_rejected: "La clé saisie est vide.",
  too_long: "La clé saisie dépasse la taille acceptée.",
};

async function linkedKey(transport: TransportAdapter, scope: string | null, id: string) {
  try {
    const { result } = await transport.executeQuery("GetSecretReferenceStatus", {
      project_id: scope,
      payload: { secret_ref_id: id },
    });
    return decodeRecordList(result, ["items", "references"]).some(
      (row) =>
        row.secret_ref_id === id &&
        row.target_id === id &&
        row.target_kind === "provider_profile" &&
        row.namespace === "provider" &&
        row.purpose === "api_key" &&
        row.scope_kind === (scope ? "project" : "user") &&
        row.scope_id === (scope ?? "default") &&
        row.status === "active",
    );
  } catch {
    return false;
  }
}

export function CloudProviderProfileForm({
  transport,
  scope,
  onSaved,
  suggestedModels,
}: {
  transport: TransportAdapter;
  scope: string | null;
  onSaved: () => void;
  suggestedModels: ReadonlyArray<{ provider: string; model: string }>;
}) {
  const titleId = useId();
  const [profileId] = useState(newUuid);
  const [provider, setProvider] = useState<RemoteProviderPreset>(INITIAL_PROVIDER);
  const [endpoint, setEndpoint] = useState<string>(INITIAL_PROVIDER.endpoint);
  const [placementClass, setPlacementClass] = useState<RemotePlacement>(
    INITIAL_PROVIDER.defaultPlacement,
  );
  const [authMode, setAuthMode] = useState<AuthMode>("secret_ref");
  const [pricingMode, setPricingMode] = useState<PricingMode>("user_declared");
  const [maxInflightInput, setMaxInflightInput] = useState<string>(
    String(INITIAL_PROVIDER.defaultMaxInflight),
  );
  const [caCertFile, setCaCertFile] = useState("");
  const [clientCertFile, setClientCertFile] = useState("");
  const [clientKeyFile, setClientKeyFile] = useState("");
  const [extraHeadersText, setExtraHeadersText] = useState("");
  const [model, setModel] = useState("");
  const [inputPrice, setInputPrice] = useState("");
  const [outputPrice, setOutputPrice] = useState("");
  const [validUntil, setValidUntil] = useState("");
  const creation = useProfileCreation(transport, onSaved);
  const { submission, setSubmission, perform, send } = creation;
  const capture = useRef<"not_started" | "unconfirmed" | "captured">("not_started");
  const pendingImport = useRef<GuiCommandInput | null>(null);

  function selectProvider(next: RemoteProviderPreset) {
    setEndpoint((previous) => (previous === provider.endpoint ? next.endpoint : previous));
    setProvider(next);
    setPlacementClass(next.defaultPlacement);
    setMaxInflightInput(String(next.defaultMaxInflight));
    if (next.defaultPlacement === "self_hosted_private") {
      setAuthMode("none");
      setPricingMode("none_local");
    } else {
      setAuthMode("secret_ref");
      setPricingMode("user_declared");
    }
  }

  function changePlacement(next: RemotePlacement) {
    setPlacementClass(next);
    if (next === "external_cloud") {
      setAuthMode("secret_ref");
      setPricingMode("user_declared");
    }
  }

  async function prepareKey(): Promise<string | null> {
    if (capture.current !== "not_started") {
      return (await linkedKey(transport, scope, profileId))
        ? null
        : "L’association de la clé reste à vérifier. Relisez le coffre avant de reprendre.";
    }
    if (!transport.completeNativeSecretImport) return IMPORT_ERRORS.no_interactive_channel;

    const begin: GuiCommandInput = pendingImport.current ?? {
      project_id: scope,
      aggregate_id: newUuid(),
      command_id: newUuid(),
      expected_revision: 0,
      payload: {
        namespace: "provider",
        purpose: "api_key",
        secret_kind: "api_key",
        target_kind: "provider_profile",
        target_id: profileId,
      },
    };
    pendingImport.current = begin;
    const begun = await transport.submitCommand("BeginSecretImport", begin);
    if (
      begun.command_id !== begin.command_id ||
      begun.aggregate_id !== begin.aggregate_id ||
      (begun.state !== "accepted" && begun.state !== "completed")
    )
      return "Le service local n’a pas confirmé l’ouverture de l’import.";
    pendingImport.current = null;

    capture.current = "unconfirmed";
    const outcome = await transport.completeNativeSecretImport({
      import_session_id: begin.aggregate_id,
      secret_ref_id: profileId,
      prompt_label: `Clé API ${provider.name}`,
      purpose: "api_key",
      max_bytes: null,
    });
    if (outcome.import_session_id !== begin.aggregate_id || outcome.secret_ref_id !== profileId) {
      return "La référence retournée ne correspond pas à cet import.";
    }
    if (outcome.state !== "completed") {
      capture.current = "not_started";
      return IMPORT_ERRORS[outcome.state];
    }
    if (outcome.byte_length_accepted <= 0) return "L’enregistrement de la clé reste à vérifier.";
    capture.current = "captured";

    const bind: GuiCommandInput = {
      project_id: scope,
      aggregate_id: profileId,
      command_id: newUuid(),
      expected_revision: 0,
      payload: {
        secret_ref_id: profileId,
        opaque_secret_ref: outcome.secret_ref_id,
        target_kind: "provider_profile",
        target_id: profileId,
        reason: "Clé fournisseur importée dans le coffre",
      },
    };
    try {
      const bound = await transport.submitCommand("SetSecretReference", bind);
      if (
        bound.command_id === bind.command_id &&
        bound.aggregate_id === profileId &&
        bound.state === "completed"
      ) {
        return null;
      }
    } catch {
      // Inspect a possibly committed binding before deciding whether configuration can proceed.
    }
    return (await linkedKey(transport, scope, profileId))
      ? null
      : "L’association de la clé reste à vérifier.";
  }

  function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submission.state !== "editing") return;
    const requiresSecret = authMode === "secret_ref" || placementClass === "external_cloud";
    if (requiresSecret && !transport.completeNativeSecretImport) return;

    const trimmedEndpoint = endpoint.trim();
    if (!trimmedEndpoint.startsWith("https://") || !isEndpointWithoutCredentials(trimmedEndpoint)) {
      setSubmission({
        state: "editing",
        error:
          "Renseignez une adresse HTTPS valide sans identifiants ni paramètres (TLS obligatoire hors loopback).",
      });
      return;
    }

    const maxInflight = Number(maxInflightInput);
    if (!Number.isSafeInteger(maxInflight) || maxInflight < 1 || maxInflight > 50) {
      setSubmission({
        state: "editing",
        error: "Le nombre d’exécutions simultanées doit être un entier entre 1 et 50.",
      });
      return;
    }

    const ca = caCertFile.trim();
    const cert = clientCertFile.trim();
    const key = clientKeyFile.trim();
    if (cert.length > 0 !== key.length > 0) {
      setSubmission({
        state: "editing",
        error: "mTLS requiert à la fois le certificat client PEM et sa clé privée PEM.",
      });
      return;
    }

    const parsedHeaders = parseExtraHeadersInput(extraHeadersText);
    if (parsedHeaders.error) {
      setSubmission({ state: "editing", error: parsedHeaders.error });
      return;
    }

    // AUD-P5-UNLEASH-001 : refus fail-closed côté client en mode Airgap / local_only.
    if (runtime.localOnlyEnforced && placementClass === "external_cloud") {
      setSubmission({
        state: "editing",
        error:
          "Mode Airgap / local_only actif : l’enregistrement d’un fournisseur Cloud externe est interdit.",
      });
      return;
    }

    // AUD-P5-UNLEASH-003 : refus fail-closed OpenRouter payant sous OPENROUTER_FREE_ONLY=true.
    if (openrouterFreeEnforced && model.trim().length > 0 && !isFreeOpenRouterModel(model)) {
      setSubmission({
        state: "editing",
        error:
          "Politique OPENROUTER_FREE_ONLY active : seuls les modèles OpenRouter `:free` (ou `openrouter/free`) sont autorisés.",
      });
      return;
    }

    const useNoneLocalPricing =
      pricingMode === "none_local" && placementClass === "self_hosted_private";
    const inputMicros = useNoneLocalPricing ? null : usdToMicros(inputPrice);
    const outputMicros = useNoneLocalPricing ? null : usdToMicros(outputPrice);
    const noticedAt = Date.now();
    const endOfDay = useNoneLocalPricing ? noticedAt : Date.parse(`${validUntil}T23:59:59.999Z`);
    if (
      !model.trim() ||
      (!useNoneLocalPricing &&
        (inputMicros === null ||
          outputMicros === null ||
          !Number.isSafeInteger(endOfDay) ||
          endOfDay < noticedAt))
    ) {
      setSubmission({
        state: "editing",
        error: useNoneLocalPricing
          ? "Renseignez un identifiant de modèle."
          : "Renseignez le modèle, ses deux tarifs observés et une date de validité.",
      });
      return;
    }

    const tlsPayload: Record<string, string> = {};
    if (ca.length > 0) tlsPayload.ca_cert_file = ca;
    if (cert.length > 0 && key.length > 0) {
      tlsPayload.client_cert_file = cert;
      tlsPayload.client_key_file = key;
    }

    const pricingPayload = useNoneLocalPricing
      ? { kind: "none_local" }
      : {
          kind: "user_declared",
          stale_policy: "block",
          entry: {
            currency: "USD",
            input_micros_per_million: inputMicros,
            output_micros_per_million: outputMicros,
            cached_input_micros_per_million: null,
            cache_write_micros_per_million: null,
            observed_at_ms: noticedAt,
            valid_until_ms: endOfDay,
            source_url: null,
          },
        };

    perform(async () => {
      if (requiresSecret) {
        let error: string | null;
        try {
          error = await prepareKey();
        } catch {
          error = "Le résultat de l’import est indisponible.";
        }
        if (error !== null) {
          setSubmission({ state: "editing", error });
          return;
        }
      }

      const payload: Record<string, unknown> = {
        provider_kind: provider.kind,
        dialect: { kind: provider.dialect, version: 1 },
        endpoint: trimmedEndpoint,
        model: model.trim(),
        locality: "approved_remote",
        placement_class: placementClass,
        server_management: "user_managed",
        auth: requiresSecret ? { kind: "secret_ref", secret_ref: profileId } : { kind: "none" },
        limits: { ...DEFAULT_PROVIDER_LIMITS, max_inflight: maxInflight },
        declared_capabilities: [],
        pricing: pricingPayload,
      };
      if (Object.keys(tlsPayload).length > 0) {
        payload.tls = tlsPayload;
      }
      if (Object.keys(parsedHeaders.headers).length > 0) {
        payload.extra_headers = parsedHeaders.headers;
      }

      await send({
        project_id: scope,
        aggregate_id: profileId,
        command_id: newUuid(),
        expected_revision: 0,
        payload,
      });
    });
  }

  const runtime = useRuntimeContext();
  const visibleProviders = PROVIDERS.filter((item) => {
    if (!runtime.hasAifmConfigured && item.kind === "aifm_relay") {
      return false;
    }
    if (runtime.localOnlyEnforced && item.defaultPlacement === "external_cloud") {
      return false;
    }
    return true;
  });

  const isFreeOpenRouterModel = (id: string): boolean => {
    const trimmed = id.trim();
    return trimmed.endsWith(":free") || trimmed.toLowerCase() === "openrouter/free";
  };
  const openrouterFreeEnforced =
    runtime.openrouterFreeOnly === true && provider.kind === "openrouter";

  const baseSuggestedModels = openrouterFreeEnforced
    ? provider.suggestedModels.filter(isFreeOpenRouterModel)
    : provider.suggestedModels;
  const mergedModelOptions = [
    ...new Set([
      ...baseSuggestedModels,
      ...suggestedModels
        .filter(
          (item) =>
            item.provider === provider.kind &&
            (!openrouterFreeEnforced || isFreeOpenRouterModel(item.model)),
        )
        .map((item) => item.model),
    ]),
  ].map((name) => ({ value: name, label: name }));

  const requiresSecret = authMode === "secret_ref" || placementClass === "external_cloud";
  const submitLabel = requiresSecret
    ? capture.current === "not_started"
      ? "Importer la clé et enregistrer"
      : "Vérifier la clé et terminer"
    : "Enregistrer le profil";

  return (
    <form className="provider-create" aria-labelledby={titleId} onSubmit={submit}>
      <h3 id={titleId}>Nouveau profil cloud ou auto-hébergé</h3>
      <p className="provider-create-note">
        Tous les modèles sont libres (catalogue, preview Gemini, LoRA ou serveur interne). Les
        tarifs cloud sont exprimés en USD par million de jetons.
      </p>
      <fieldset className="provider-create-fields" disabled={submission.state !== "editing"}>
        <label>
          Fournisseur
          <select
            className="control-input"
            disabled={capture.current !== "not_started"}
            value={provider.kind}
            onChange={(event) => {
              const next = PROVIDERS.find(({ kind }) => kind === event.currentTarget.value);
              if (next) selectProvider(next);
            }}
          >
            {visibleProviders.map(({ kind, name }) => (
              <option key={kind} value={kind}>
                {name}
              </option>
            ))}
          </select>
        </label>
        <label>
          Adresse du serveur (HTTPS)
          <input
            className="control-input"
            type="url"
            autoComplete="off"
            value={endpoint}
            required
            onChange={(event) => {
              setEndpoint(event.currentTarget.value);
            }}
          />
        </label>
        <SmartField
          label="Modèle"
          value={model}
          options={mergedModelOptions}
          allowCustomValue
          required
          disabled={submission.state !== "editing"}
          onValueChange={setModel}
        />
        {provider.suggestedModels.length > 0 ? (
          <div className="provider-model-chips" role="group" aria-label="Modèles suggérés">
            {provider.suggestedModels.map((suggested) => (
              <Button
                key={suggested}
                className="control-button provider-chip"
                isDisabled={submission.state !== "editing"}
                onPress={() => {
                  setModel(suggested);
                }}
              >
                {suggested}
              </Button>
            ))}
          </div>
        ) : null}
        {pricingMode === "user_declared" ? (
          <>
            <label>
              Tarif d’entrée
              <input
                className="control-input"
                inputMode="decimal"
                placeholder="Ex. 1,50"
                value={inputPrice}
                onChange={(event) => {
                  setInputPrice(event.currentTarget.value);
                }}
                required
              />
            </label>
            <label>
              Tarif de sortie
              <input
                className="control-input"
                inputMode="decimal"
                placeholder="Ex. 5,00"
                value={outputPrice}
                onChange={(event) => {
                  setOutputPrice(event.currentTarget.value);
                }}
                required
              />
            </label>
            <label>
              Valables jusqu’au
              <input
                className="control-input"
                type="date"
                value={validUntil}
                onChange={(event) => {
                  setValidUntil(event.currentTarget.value);
                }}
                required
              />
            </label>
          </>
        ) : null}
      </fieldset>
      <details className="local-disclosure provider-tls-section">
        <summary>Sécurité réseau &amp; TLS privé (CA PEM / mTLS)</summary>
        <fieldset className="provider-create-fields" disabled={submission.state !== "editing"}>
          <label>
            Classe de placement
            <select
              className="control-input"
              value={placementClass}
              onChange={(event) => {
                const value = event.currentTarget.value;
                if (value === "external_cloud" || value === "self_hosted_private") {
                  changePlacement(value);
                }
              }}
            >
              <option value="external_cloud">Cloud externe public (HTTPS)</option>
              <option value="self_hosted_private" disabled={!provider.supportsSelfHosted}>
                Auto-hébergé privé (LAN / VPC / K8s)
              </option>
            </select>
          </label>
          <label>
            Authentification
            <select
              className="control-input"
              value={authMode}
              onChange={(event) => {
                const value = event.currentTarget.value;
                if (value === "secret_ref" || value === "none") {
                  setAuthMode(value);
                }
              }}
            >
              <option value="secret_ref">Clé API (coffre sécurisé)</option>
              <option value="none" disabled={placementClass !== "self_hosted_private"}>
                Aucune (réseau privé / mTLS uniquement)
              </option>
            </select>
          </label>
          <label>
            Tarification
            <select
              className="control-input"
              value={pricingMode}
              onChange={(event) => {
                const value = event.currentTarget.value;
                if (value === "user_declared" || value === "none_local") {
                  setPricingMode(value);
                }
              }}
            >
              <option value="user_declared">Tarifs déclarés (USD / 1M jetons)</option>
              <option value="none_local" disabled={placementClass !== "self_hosted_private"}>
                Sans tarif fournisseur (auto-hébergé)
              </option>
            </select>
          </label>
          <label>
            Exécutions simultanées
            <input
              className="control-input"
              type="number"
              min={1}
              max={50}
              step={1}
              value={maxInflightInput}
              onChange={(event) => {
                setMaxInflightInput(event.currentTarget.value);
              }}
            />
          </label>
          <label>
            Certificat d’autorité privée (PEM)
            <input
              className="control-input mono"
              type="text"
              autoComplete="off"
              placeholder="/etc/ssl/certs/internal-ca.pem"
              value={caCertFile}
              onChange={(event) => {
                setCaCertFile(event.currentTarget.value);
              }}
            />
          </label>
          <label>
            Certificat client (TLS mutuel)
            <input
              className="control-input mono"
              type="text"
              autoComplete="off"
              placeholder="/etc/ssl/certs/client.pem"
              value={clientCertFile}
              onChange={(event) => {
                setClientCertFile(event.currentTarget.value);
              }}
            />
          </label>
          <label>
            Clé privée client (TLS mutuel)
            <input
              className="control-input mono"
              type="text"
              autoComplete="off"
              placeholder="/etc/ssl/private/client.key"
              value={clientKeyFile}
              onChange={(event) => {
                setClientKeyFile(event.currentTarget.value);
              }}
            />
          </label>
          <label>
            En-têtes HTTP personnalisés (non secrets)
            <textarea
              className="control-input mono"
              rows={2}
              placeholder={"HTTP-Referer: https://app.example\nX-Title: Unleash"}
              value={extraHeadersText}
              onChange={(event) => {
                setExtraHeadersText(event.currentTarget.value);
              }}
            />
          </label>
        </fieldset>
      </details>
      <p className="provider-create-note">
        {requiresSecret
          ? transport.completeNativeSecretImport
            ? "Votre clé API sera demandée dans la fenêtre sécurisée du système (jamais dans l’URL ni dans le navigateur)."
            : "En mode Web sécurisé, les clés API sont provisionnées côté hôte (jamais saisies dans le navigateur)."
          : "Profil auto-hébergé privé sans clé API : connexion HTTPS chiffrée obligatoire, certificats vérifiés côté service local."}
      </p>
      <ProfileCreationFeedback
        creation={creation}
        submitLabel={submitLabel}
        disabled={requiresSecret && transport.completeNativeSecretImport === undefined}
      />
    </form>
  );
}
