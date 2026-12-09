// SPDX-License-Identifier: Apache-2.0
import { useId, useState, type SubmitEvent } from "react";
import type { ProviderProfileRow } from "../ipc/providerProfileViews";
import type { GuiCommandInput, TransportAdapter } from "../ipc/types";
import { SmartField } from "./SmartField";
import {
  DEFAULT_PROVIDER_LIMITS,
  ProfileCreationFeedback,
  isEndpointWithoutCredentials,
  useProfileCreation,
} from "./profileCreation";
import { newUuid } from "../ipc/uuid";

type LocalProvider = {
  readonly kind: string;
  readonly name: string;
  readonly dialect: string;
  readonly endpoint: string;
  readonly explicitPlacement: boolean;
  readonly suggestedModels: readonly string[];
};

const providers: readonly LocalProvider[] = [
  {
    kind: "ollama",
    name: "Ollama",
    dialect: "ollama_chat",
    endpoint: "http://127.0.0.1:11434",
    explicitPlacement: false,
    suggestedModels: ["qwen3:8b", "llama3.3:latest", "deepseek-r1:8b"],
  },
  {
    kind: "lmstudio",
    name: "LM Studio",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:1234/v1",
    explicitPlacement: false,
    suggestedModels: ["qwen3-8b-instruct", "gemma-3-12b-it"],
  },
  {
    kind: "llama_cpp",
    name: "llama.cpp",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:8080/v1",
    explicitPlacement: false,
    suggestedModels: ["qwen3-8b-q4_k_m.gguf"],
  },
  {
    kind: "mlx",
    name: "MLX (Apple Silicon)",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:8080/v1",
    explicitPlacement: true,
    suggestedModels: ["mlx-community/Qwen3-8B-4bit", "mlx-community/gemma-3-12b-it-4bit"],
  },
  {
    kind: "vllm",
    name: "vLLM (local)",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:8000/v1",
    explicitPlacement: true,
    suggestedModels: ["Qwen/Qwen3-32B"],
  },
  {
    kind: "sglang",
    name: "SGLang (local)",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:30000/v1",
    explicitPlacement: true,
    suggestedModels: ["Qwen/Qwen3-32B"],
  },
  {
    kind: "ramalama",
    name: "RamaLama",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:8080/v1",
    explicitPlacement: true,
    suggestedModels: ["qwen3:8b"],
  },
  {
    kind: "localai",
    name: "LocalAI",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:8080/v1",
    explicitPlacement: true,
    suggestedModels: ["qwen3-8b"],
  },
  {
    kind: "jan",
    name: "Jan",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:1337/v1",
    explicitPlacement: true,
    suggestedModels: ["qwen3-8b"],
  },
];

const INITIAL_LOCAL_PROVIDER: LocalProvider = providers[0] as LocalProvider;

export function LocalProviderProfileForm({
  transport,
  scope,
  onSaved,
  profiles = [],
}: {
  transport: TransportAdapter;
  scope: string | null;
  onSaved: () => void;
  profiles?: readonly ProviderProfileRow[];
}) {
  const id = useId();
  const [provider, setProvider] = useState<LocalProvider>(INITIAL_LOCAL_PROVIDER);
  const [endpoint, setEndpoint] = useState<string>(INITIAL_LOCAL_PROVIDER.endpoint);
  const [model, setModel] = useState("");
  const [maxInflightInput, setMaxInflightInput] = useState("1");
  const creation = useProfileCreation(transport, onSaved);
  const { submission, setSubmission, perform, send } = creation;

  function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submission.state !== "editing") {
      return;
    }
    const maxInflight = Number(maxInflightInput);
    if (!Number.isSafeInteger(maxInflight) || maxInflight < 1 || maxInflight > 50) {
      setSubmission({
        state: "editing",
        error: "La concurrence maximale (max_inflight) doit être un entier entre 1 et 50.",
      });
      return;
    }
    if (!model.trim() || !isEndpointWithoutCredentials(endpoint.trim())) {
      setSubmission({
        state: "editing",
        error: "Renseignez un modèle et une adresse HTTP ou HTTPS sans identifiants ni paramètres.",
      });
      return;
    }
    const payload: Record<string, unknown> = {
      provider_kind: provider.kind,
      dialect: { kind: provider.dialect, version: 1 },
      endpoint: endpoint.trim(),
      model: model.trim(),
      locality: "local_only",
      server_management: "user_managed",
      auth: { kind: "none" },
      limits: { ...DEFAULT_PROVIDER_LIMITS, max_inflight: maxInflight },
      declared_capabilities: [],
      pricing: { kind: "none_local" },
    };
    if (provider.explicitPlacement) {
      payload.placement_class = "local_loopback";
    }
    const request: GuiCommandInput = {
      command_id: newUuid(),
      aggregate_id: newUuid(),
      project_id: scope,
      expected_revision: 0,
      payload,
    };
    perform(() => send(request));
  }

  const registeredForProvider = new Set(
    profiles
      .filter((profile) => profile.provider === provider.kind)
      .map((profile) => profile.model),
  );
  const modelOptions = [
    ...[...registeredForProvider].map((name) => ({
      value: name,
      label: name,
      description: "Nom utilisé dans un profil enregistré",
    })),
    ...provider.suggestedModels
      .filter((name) => !registeredForProvider.has(name))
      .map((name) => ({
        value: name,
        label: name,
        description: "Exemple suggéré (identifiant libre)",
      })),
  ];

  return (
    <form className="provider-create" aria-labelledby={`${id}-title`} onSubmit={submit}>
      <h3 id={`${id}-title`}>Nouveau profil local</h3>
      <fieldset className="provider-create-fields" disabled={submission.state !== "editing"}>
        <label>
          Fournisseur
          <select
            className="control-input"
            value={provider.kind}
            onChange={(event) => {
              const next = providers.find(({ kind }) => kind === event.currentTarget.value);
              if (next) {
                setEndpoint((previous) =>
                  previous === provider.endpoint ? next.endpoint : previous,
                );
                setProvider(next);
              }
            }}
          >
            {providers.map(({ kind, name }) => (
              <option key={kind} value={kind}>
                {name}
              </option>
            ))}
          </select>
        </label>
        <label>
          Adresse du serveur
          <input
            className="control-input"
            type="url"
            autoComplete="off"
            aria-describedby={`${id}-hint`}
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
          placeholder="Nom du modèle installé"
          options={modelOptions}
          allowCustomValue
          required
          disabled={submission.state !== "editing"}
          onValueChange={setModel}
        />
        <label>
          Concurrence maximale (max_inflight)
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
      </fieldset>
      <p className="provider-create-note" id={`${id}-hint`}>
        {provider.kind === "ollama"
          ? "Indiquez l’adresse loopback (127.0.0.1, ::1 ou localhost) du serveur Ollama sans /api/chat. Politique local_only vérifiée (anti-faux-local, aucun repli cloud)."
          : "Indiquez l’adresse loopback (127.0.0.1, ::1 ou localhost) avec le chemin /v1 compatible OpenAI. Politique local_only vérifiée (anti-faux-local, aucun repli cloud)."}
      </p>
      <ProfileCreationFeedback creation={creation} />
    </form>
  );
}
