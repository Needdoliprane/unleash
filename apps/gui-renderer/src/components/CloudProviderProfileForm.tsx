// SPDX-License-Identifier: Apache-2.0

import { useId, useRef, useState, type SubmitEvent } from "react";
import type { GuiCommandInput, NativeSecretImportState, TransportAdapter } from "../ipc/types";
import { usdToMicros } from "../ipc/usdAmount";
import { newUuid } from "../ipc/uuid";
import { decodeRecordList } from "../spaces/shared";
import { SmartField } from "./SmartField";
import {
  DEFAULT_PROVIDER_LIMITS,
  ProfileCreationFeedback,
  useProfileCreation,
} from "./profileCreation";

const providers = [
  {
    kind: "openai",
    name: "OpenAI",
    dialect: "openai_responses",
    endpoint: "https://api.openai.com/v1",
  },
  {
    kind: "anthropic",
    name: "Anthropic",
    dialect: "anthropic_messages",
    endpoint: "https://api.anthropic.com/v1",
  },
] as const;
type CloudProvider = (typeof providers)[number];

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
  const [provider, setProvider] = useState<CloudProvider>(providers[0]);
  const [model, setModel] = useState("");
  const [inputPrice, setInputPrice] = useState("");
  const [outputPrice, setOutputPrice] = useState("");
  const [validUntil, setValidUntil] = useState("");
  const creation = useProfileCreation(transport, onSaved);
  const { submission, setSubmission, perform, send } = creation;
  const capture = useRef<"not_started" | "unconfirmed" | "captured">("not_started");
  const pendingImport = useRef<GuiCommandInput | null>(null);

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
      return "Le daemon n’a pas confirmé l’ouverture de l’import.";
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
    if (submission.state !== "editing" || !transport.completeNativeSecretImport) return;

    const inputMicros = usdToMicros(inputPrice);
    const outputMicros = usdToMicros(outputPrice);
    const noticedAt = Date.now();
    const endOfDay = Date.parse(`${validUntil}T23:59:59.999Z`);
    if (
      !model.trim() ||
      inputMicros === null ||
      outputMicros === null ||
      !Number.isSafeInteger(endOfDay) ||
      endOfDay < noticedAt
    ) {
      setSubmission({
        state: "editing",
        error: "Renseignez le modèle, ses deux tarifs observés et une date de validité.",
      });
      return;
    }

    perform(async () => {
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

      await send({
        project_id: scope,
        aggregate_id: profileId,
        command_id: newUuid(),
        expected_revision: 0,
        payload: {
          provider_kind: provider.kind,
          dialect: { kind: provider.dialect, version: 1 },
          endpoint: provider.endpoint,
          model: model.trim(),
          locality: "approved_remote",
          server_management: "user_managed",
          auth: { kind: "secret_ref", secret_ref: profileId },
          limits: DEFAULT_PROVIDER_LIMITS,
          declared_capabilities: [],
          pricing: {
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
          },
        },
      });
    });
  }

  return (
    <form className="provider-create" aria-labelledby={titleId} onSubmit={submit}>
      <h3 id={titleId}>Nouveau profil cloud</h3>
      <p className="provider-create-note">
        Les tarifs d’entrée et de sortie sont exprimés en USD par million de jetons.
      </p>
      <fieldset className="provider-create-fields" disabled={submission.state !== "editing"}>
        <label>
          Fournisseur
          <select
            className="control-input"
            disabled={capture.current !== "not_started"}
            value={provider.kind}
            onChange={(event) => {
              const next = providers.find(({ kind }) => kind === event.currentTarget.value);
              if (next) setProvider(next);
            }}
          >
            {providers.map(({ kind, name }) => (
              <option key={kind} value={kind}>
                {name}
              </option>
            ))}
          </select>
        </label>
        <SmartField
          label="Modèle"
          value={model}
          options={[
            ...new Set(
              suggestedModels
                .filter((item) => item.provider === provider.kind)
                .map((item) => item.model),
            ),
          ].map((name) => ({
            value: name,
            label: name,
          }))}
          allowCustomValue
          required
          disabled={submission.state !== "editing"}
          onValueChange={setModel}
        />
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
      </fieldset>
      <p className="provider-create-note">
        {transport.completeNativeSecretImport
          ? "Votre clé API sera demandée dans la fenêtre sécurisée du système."
          : "Ouvrez Unleash sur le bureau pour importer la clé API."}
      </p>
      <ProfileCreationFeedback
        creation={creation}
        submitLabel={
          capture.current === "not_started"
            ? "Importer la clé et enregistrer"
            : "Vérifier la clé et terminer"
        }
        disabled={transport.completeNativeSecretImport === undefined}
      />
    </form>
  );
}
