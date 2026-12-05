// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import { LocalProviderProfileForm } from "../../components/LocalProviderProfileForm";
import { SmartField } from "../../components/SmartField";
import {
  profileDetail,
  profilePage,
  type ProviderDataLocality,
  type ProviderProfileRow,
} from "../../ipc/providerProfileViews";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import type { ChatReference } from "./chatViews";

const PROVIDERS = new Map([
  ["openai", "OpenAI · API"],
  ["anthropic", "Anthropic · API"],
  ["ollama", "Ollama · serveur"],
  ["lmstudio", "LM Studio · serveur"],
  ["llama_cpp", "llama.cpp · serveur"],
  ["openai_compatible", "Compatible OpenAI · serveur"],
]);

function qualificationLabel(value: string) {
  return value === "required" ? "Qualification requise" : value;
}

function localityLabel(value: ProviderDataLocality | null) {
  switch (value) {
    case "local_only":
      return "Local uniquement";
    case "approved_remote":
      return "Distant autorisé (cloud possible)";
    case null:
      return "Localité inconnue";
  }
}

type ScopedProfile = ProviderProfileRow & { projectId: string | null };

function profilesRequest(projectId: string | null, cursor: string | null): GuiQueryInput {
  return { project_id: projectId, payload: { limit: 50, after_profile_id: cursor } };
}

export function ChatModelPicker({
  transport,
  projectId,
  onConfigureModel,
  onReference,
  writeLocked,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  onConfigureModel: () => void;
  onReference: (reference: ChatReference) => void;
  writeLocked: boolean;
}) {
  const [cursor, setCursor] = useState({
    personal: null as string | null,
    project: null as string | null,
  });
  const [chosen, setChosen] = useState<ScopedProfile | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [configuring, setConfiguring] = useState(false);

  const userRequest = useMemo(() => profilesRequest(null, cursor.personal), [cursor.personal]);
  const projectRequest = useMemo(
    () => (projectId === null ? null : profilesRequest(projectId, cursor.project)),
    [cursor.project, projectId],
  );
  const personal = useIpcRead(transport, "ListProviderProfiles", userRequest, profilePage, attempt);
  const forProject = useIpcRead(
    transport,
    "ListProviderProfiles",
    projectRequest,
    profilePage,
    attempt,
  );

  const projectProfiles: ScopedProfile[] =
    forProject.state === "ready"
      ? forProject.data.profiles.map((profile) => ({ ...profile, projectId }))
      : [];
  const personalProfiles: ScopedProfile[] =
    personal.state === "ready"
      ? personal.data.profiles.map((profile) => ({ ...profile, projectId: null }))
      : [];
  const profiles = [...projectProfiles, ...personalProfiles];
  const suggested =
    projectProfiles.length === 1
      ? projectProfiles[0]
      : profiles.length === 1
        ? profiles[0]
        : undefined;
  const selected =
    chosen === null
      ? (suggested ?? null)
      : (profiles.find((profile) => profile.reference === chosen.reference) ?? chosen);
  const choices =
    selected !== null && !profiles.some((profile) => profile.reference === selected.reference)
      ? [selected, ...profiles]
      : profiles;
  const selectedId = selected?.id;
  const selectedVersion = selected?.version;
  const selectedScope = selected?.projectId ?? null;
  const selectionRequest = useMemo<GuiQueryInput | null>(
    () =>
      selectedId === undefined || selectedVersion === undefined
        ? null
        : {
            project_id: selectedScope,
            payload: { profile_id: selectedId, profile_version: selectedVersion },
          },
    [selectedId, selectedScope, selectedVersion],
  );
  const detail = useIpcRead(
    transport,
    "GetProviderProfile",
    selectionRequest,
    profileDetail,
    attempt,
  );
  const exact =
    detail.state === "ready" &&
    detail.data.id === selected?.id &&
    detail.data.version === selected.version &&
    detail.data.reference === selected.reference
      ? detail.data
      : null;

  const sources = projectId === null ? [personal] : [personal, forProject];
  const loading = sources.some((source) => source.state === "loading");
  const unavailable = sources.some((source) => source.state === "error");
  const nextPersonal = personal.state === "ready" ? personal.data.next : null;
  const nextProject = forProject.state === "ready" ? forProject.data.next : null;

  function refresh() {
    setCursor({ personal: null, project: null });
    setChosen(null);
    setAttempt((next) => next + 1);
  }

  return (
    <div className="chat-models">
      <div className="chat-model-control">
        {choices.length > 0 ? (
          <SmartField
            label="Profil de modèle"
            options={choices.map((profile) => ({
              value: profile.reference,
              label: profile.model,
              description: `${PROVIDERS.get(profile.provider) ?? profile.provider} · ${profile.projectId === null ? "Personnel" : "Projet"} · ${localityLabel(profile.dataLocality)} · ${qualificationLabel(profile.qualification)}`,
            }))}
            value={selected?.reference ?? ""}
            onValueChange={(reference) => {
              const profile = choices.find((item) => item.reference === reference);
              if (profile) setChosen(profile);
            }}
            placeholder="Choisir un profil…"
          />
        ) : loading ? (
          <p role="status" className="chat-muted">
            Lecture des profils…
          </p>
        ) : (
          <p className="chat-muted">
            {unavailable ? "Lecture des profils indisponible." : "Aucun modèle configuré."}
          </p>
        )}
        <div className="chat-inline">
          <Button
            className="chat-text-button"
            isDisabled={writeLocked}
            onPress={() => {
              setConfiguring(true);
            }}
          >
            {choices.length === 0 ? "Configurer un modèle" : "Configurer"}
          </Button>
          {unavailable ? (
            <Button className="chat-text-button" onPress={refresh}>
              Relire les profils
            </Button>
          ) : null}
        </div>
      </div>
      {selected && exact ? (
        <div className="chat-model-detail">
          <span>
            {PROVIDERS.get(selected.provider) ?? selected.provider} ·{" "}
            {localityLabel(exact.dataLocality)} · {qualificationLabel(exact.qualification)}
          </span>
          {exact.configurationDigest === null ? null : (
            <Button
              className="chat-text-button"
              isDisabled={writeLocked}
              onPress={() => {
                if (exact.configurationDigest === null) return;
                onReference({
                  label: selected.model,
                  description: "Profil de modèle",
                  attachment: {
                    kind: "provider_profile",
                    id: exact.reference,
                    digest: exact.configurationDigest,
                  },
                });
              }}
            >
              Citer ce profil
            </Button>
          )}
          <details className="chat-technical">
            <summary>Détails du profil</summary>
            <dl>
              <dt>Version</dt>
              <dd>{selected.version}</dd>
              <dt>Référence</dt>
              <dd>{exact.reference}</dd>
              <dt>Empreinte</dt>
              <dd>{exact.configurationDigest ?? "Indisponible"}</dd>
              <dt>Politique de localité</dt>
              <dd>{localityLabel(exact.dataLocality)}</dd>
              <dt>Lieu d’inférence observé</dt>
              <dd>Aucune observation pour ce fil.</dd>
            </dl>
          </details>
        </div>
      ) : selected ? (
        <p className="chat-muted" role="status">
          {detail.state === "loading" ? "Lecture du profil…" : "Détails du profil indisponibles."}
        </p>
      ) : null}
      {nextProject || nextPersonal || cursor.project || cursor.personal ? (
        <div className="chat-inline">
          {cursor.project || cursor.personal ? (
            <Button className="chat-text-button" onPress={refresh}>
              Premiers profils
            </Button>
          ) : null}
          {nextProject ? (
            <Button
              className="chat-text-button"
              onPress={() => {
                setCursor({ ...cursor, project: nextProject });
              }}
            >
              Autres profils du projet
            </Button>
          ) : null}
          {nextPersonal ? (
            <Button
              className="chat-text-button"
              onPress={() => {
                setCursor({ ...cursor, personal: nextPersonal });
              }}
            >
              Autres profils personnels
            </Button>
          ) : null}
        </div>
      ) : null}
      {configuring ? (
        <ModalOverlay className="chat-overlay" isOpen isDismissable onOpenChange={setConfiguring}>
          <Modal className="chat-dialog-shell">
            <Dialog className="chat-dialog">
              <Heading slot="title">Configurer un modèle</Heading>
              <LocalProviderProfileForm
                transport={transport}
                scope={projectId}
                onSaved={() => {
                  refresh();
                  setConfiguring(false);
                }}
              />
              <div className="chat-inline">
                <Button className="control-button" onPress={onConfigureModel}>
                  Ouvrir les paramètres
                </Button>
                <Button
                  className="chat-text-button"
                  onPress={() => {
                    setConfiguring(false);
                  }}
                >
                  Fermer
                </Button>
              </div>
            </Dialog>
          </Modal>
        </ModalOverlay>
      ) : null}
    </div>
  );
}
