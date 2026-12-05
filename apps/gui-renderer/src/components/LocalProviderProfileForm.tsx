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

const providers = [
  { kind: "ollama", name: "Ollama", dialect: "ollama_chat", endpoint: "http://127.0.0.1:11434" },
  {
    kind: "lmstudio",
    name: "LM Studio",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:1234/v1",
  },
  {
    kind: "llama_cpp",
    name: "llama.cpp",
    dialect: "openai_chat_completions",
    endpoint: "http://127.0.0.1:8080/v1",
  },
] as const;

type LocalProvider = (typeof providers)[number];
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
  const [provider, setProvider] = useState<LocalProvider>(providers[0]);
  const [endpoint, setEndpoint] = useState<string>(providers[0].endpoint);
  const [model, setModel] = useState("");
  const creation = useProfileCreation(transport, onSaved);
  const { submission, setSubmission, perform, send } = creation;

  function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submission.state !== "editing") {
      return;
    }
    if (!model.trim() || !isEndpointWithoutCredentials(endpoint.trim())) {
      setSubmission({
        state: "editing",
        error: "Renseignez un modèle et une adresse HTTP ou HTTPS sans identifiants ni paramètres.",
      });
      return;
    }
    const request: GuiCommandInput = {
      command_id: newUuid(),
      aggregate_id: newUuid(),
      project_id: scope,
      expected_revision: 0,
      payload: {
        provider_kind: provider.kind,
        dialect: { kind: provider.dialect, version: 1 },
        endpoint: endpoint.trim(),
        model: model.trim(),
        locality: "local_only",
        server_management: "user_managed",
        auth: { kind: "none" },
        limits: DEFAULT_PROVIDER_LIMITS,
        declared_capabilities: [],
        pricing: { kind: "none_local" },
      },
    };
    perform(() => send(request));
  }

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
          options={[
            ...new Set(
              profiles
                .filter((profile) => profile.provider === provider.kind)
                .map((profile) => profile.model),
            ),
          ].map((name) => ({
            value: name,
            label: name,
            description: "Nom utilisé dans un profil enregistré",
          }))}
          allowCustomValue
          required
          disabled={submission.state !== "editing"}
          onValueChange={setModel}
        />
      </fieldset>
      <p className="provider-create-note" id={`${id}-hint`}>
        {provider.kind === "ollama"
          ? "Indiquez l’adresse et le port du serveur Ollama, sans /api/chat. Unleash ajoute la route adaptée à chaque test."
          : "Indiquez l’adresse et le port du serveur avec le chemin /v1 de son API compatible OpenAI."}
      </p>
      <ProfileCreationFeedback creation={creation} />
    </form>
  );
}
