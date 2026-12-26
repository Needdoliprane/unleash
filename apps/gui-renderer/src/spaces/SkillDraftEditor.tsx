// SPDX-License-Identifier: Apache-2.0

import { useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { CatalogDetails, CatalogSteps, dateLabel } from "./catalogPresentation";
import {
  CommandFeedbackBox,
  asOptionalRecord,
  decodeRecordList,
  isValidUuid,
  readOptionalNumber,
  readOptionalString,
  readString,
  useSpaceCommand,
} from "./shared";

const templates = [
  { value: "skill.relecture", label: "Relecture" },
  { value: "skill.synthese", label: "Synthèse" },
  { value: "skill.reconciliation", label: "Réconciliation" },
];
const initialContent =
  "## Objectif\nRelire le document et relever les points à vérifier.\n\n## Sortie attendue\nPrésenter les corrections proposées et citer les passages concernés.";

function decodeDiscoveries(value: unknown) {
  return decodeRecordList(value, ["items"]).flatMap((record) => {
    const id = readOptionalString(record, "entry_id");
    const provenance = asOptionalRecord(record.provenance);
    if (!id || !isValidUuid(id) || !provenance || provenance.source_kind !== "discovery_receipt")
      return [];
    const timestamp = readOptionalNumber(provenance, "observed_at_ms");
    const description = timestamp === null ? null : dateLabel(timestamp);
    const decision = readString(record, "title", "");
    return [
      {
        value: id,
        label:
          decision === "create"
            ? "Création consignée"
            : decision === "reuse"
              ? "Réutilisation consignée"
              : "Décision de découverte",
        description: description ?? undefined,
        keywords: [id],
      },
    ];
  });
}

export function SkillDraftEditor({
  draftId,
  transport,
  projectId,
  readOnlySession,
  onChange,
}: {
  draftId: string;
  transport: TransportAdapter;
  projectId: string | null;
  readOnlySession?: boolean;
  onChange: () => void;
}) {
  const { remoteSession } = useRuntimeContext();
  const isReadOnly = readOnlySession ?? remoteSession?.read_only === true;
  const [name, setName] = useState("skill.relecture");
  const [content, setContent] = useState(initialContent);
  const [revision, setRevision] = useState(0);
  const [discoveryId, setDiscoveryId] = useState("");
  const [saved, setSaved] = useState<{ name: string; content: string } | null>(null);
  const saving = useRef<{ name: string; content: string } | null>(null);
  const dirty = saved !== null && (name !== saved.name || content !== saved.content);
  const command = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "CreateSkillDraft" || operation === "SaveSkillDraft") {
      setRevision(receipt.new_revision);
      setSaved(saving.current);
    } else if (operation === "ValidateSkill") {
      setRevision(receipt.new_revision);
    }
    onChange();
  });
  const busy = command.state.kind === "submitting";
  // AUD-P5-UNLEASH-018 : charger les reçus de découverte y compris en portée globale (`projectId === null`).
  const discoveryReq = useMemo<GuiQueryInput | null>(
    () =>
      revision > 0 ? { project_id: projectId, payload: { kinds: ["discovery_receipt"] } } : null,
    [projectId, revision],
  );
  const discoveries = useIpcRead(transport, "SearchKnowledge", discoveryReq, decodeDiscoveries);
  const choices =
    discoveries.state === "ready" ? discoveries.data : (discoveries.previousData ?? []);
  const selectedDiscovery = choices.find((choice) => choice.value === discoveryId);
  const published =
    command.state.kind === "receipt" &&
    command.state.operation === "PublishSkillVersion" &&
    command.state.receipt.state === "completed";

  return (
    <CatalogDetails title="Nouvelle compétence" action>
      <CatalogSteps
        label="Étapes de création d’une compétence"
        labels={["Consignes", "Vérification", "Publication"]}
        activeStep={published ? 2 : revision > 0 ? 1 : 0}
      />
      <SmartField
        label="Nom de la compétence"
        options={templates}
        allowCustomValue
        value={name}
        onValueChange={setName}
        disabled={isReadOnly || busy}
      />
      <label className="space-field">
        <span>Consignes</span>
        <textarea
          className="control-input"
          rows={6}
          value={content}
          disabled={isReadOnly || busy}
          onChange={(event) => {
            setContent(event.currentTarget.value);
          }}
        />
      </label>
      <div className="space-actions">
        <Button
          className="control-button control-button-primary"
          isDisabled={isReadOnly || busy || !name.trim() || !content.trim()}
          onPress={() => {
            saving.current = { name, content };
            void command.submit(revision > 0 ? "SaveSkillDraft" : "CreateSkillDraft", {
              projectId,
              aggregateId: draftId,
              expectedRevision: revision,
              payload: { skill_id: name.trim(), content },
            });
          }}
        >
          {revision > 0 ? "Enregistrer les modifications" : "Créer le brouillon"}
        </Button>
        {revision > 0 ? (
          <Button
            className="control-button"
            isDisabled={isReadOnly || busy || dirty}
            onPress={() => {
              void command.submit("ValidateSkill", {
                projectId,
                aggregateId: draftId,
                expectedRevision: revision,
                payload: {},
              });
            }}
          >
            Vérifier le brouillon
          </Button>
        ) : null}
      </div>
      {revision > 0 ? (
        <div className="catalog-stack">
          {dirty ? (
            <p className="catalog-caption">
              Enregistrez vos modifications avant de vérifier ou de publier.
            </p>
          ) : null}
          <SmartField
            label="Reçu de découverte"
            options={choices}
            placeholder="Choisir le reçu lié à cette compétence"
            clearable
            value={selectedDiscovery?.value ?? ""}
            onValueChange={setDiscoveryId}
            loading={discoveries.state === "loading"}
            emptyMessage={
              discoveries.state === "error"
                ? "Impossible de charger les reçus de découverte."
                : projectId
                  ? "Aucun reçu de découverte dans le projet."
                  : "Aucun reçu de découverte global disponible."
            }
          />
          <p className="catalog-caption">
            La publication nécessite une vérification réussie et un reçu de découverte.
          </p>
          <div className="space-actions">
            <Button
              className="control-button"
              isDisabled={isReadOnly || busy || dirty || !selectedDiscovery}
              onPress={() => {
                if (!selectedDiscovery) return;
                void command.submit("PublishSkillVersion", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: revision,
                  payload: { discovery_receipt_id: selectedDiscovery.value },
                });
              }}
            >
              Publier la compétence
            </Button>
          </div>
        </div>
      ) : null}
      <CommandFeedbackBox
        state={command.state}
        testId="studio-draft-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
    </CatalogDetails>
  );
}
