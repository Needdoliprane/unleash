// SPDX-License-Identifier: Apache-2.0

import { useMemo, useState } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import { SmartField } from "../../components/SmartField";
import { workflowLabel } from "../../components/workflows/workflowGraphModel";
import { list, projectChoices, record, text } from "../../ipc/projections";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { isValidUuid } from "../shared";
import { optionalText, referenceKey, type ChatReference } from "./chatViews";
import { useSearchTerm } from "./useSearchTerm";

function projectReferences(value: unknown): ChatReference[] {
  return projectChoices(value).map(({ id, name }) => ({
    label: name,
    description: "Projet",
    attachment: { kind: "project", id },
  }));
}

function workflowReferences(value: unknown): ChatReference[] {
  return list(record(value).items).map((item) => {
    const fields = record(item);
    const workflowId = text(fields.workflow_id);
    const digest = optionalText(fields.digest);
    return {
      label: isValidUuid(workflowId) ? "Workflow sans titre" : workflowLabel(workflowId),
      description: `Workflow · version ${String(fields.version)}`,
      keywords: [workflowId],
      attachment: {
        kind: "workflow_version",
        id: text(fields.workflow_version_id),
        ...(digest === null ? {} : { digest }),
      },
    };
  });
}

function skillReferences(value: unknown): ChatReference[] {
  return list(record(value).items).flatMap((item) => {
    const fields = record(item);
    const id = optionalText(fields.version_id);
    return id === null
      ? []
      : [
          {
            label: text(fields.id),
            description: `Compétence · version ${String(fields.version)}`,
            attachment: { kind: "skill_version", id },
          },
        ];
  });
}

function knowledgeReferences(value: unknown): ChatReference[] {
  return list(record(value).items).map((item) => {
    const fields = record(item);
    return {
      label: text(fields.title),
      description: "Connaissance",
      attachment: { kind: text(fields.kind), id: text(fields.entry_id) },
    };
  });
}

export function ChatReferencePicker({
  transport,
  projectId,
  onSelect,
  onClose,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  onSelect: (reference: ChatReference) => void;
  onClose: () => void;
}) {
  const [input, setInput] = useState("");
  const term = useSearchTerm(input);
  const projectRequest = useMemo<GuiQueryInput | null>(
    () => (projectId === null ? null : { project_id: projectId, payload: {} }),
    [projectId],
  );
  const workflowRequest = useMemo<GuiQueryInput | null>(
    () => (projectId === null ? null : { project_id: projectId, payload: { page_size: 100 } }),
    [projectId],
  );
  const searchRequest = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: { query: term, page_size: 25 } }),
    [projectId, term],
  );

  const projects = useIpcRead(transport, "ListProjects", projectRequest, projectReferences);
  const workflows = useIpcRead(transport, "ListWorkflows", workflowRequest, workflowReferences);
  const skills = useIpcRead(transport, "SearchSkills", searchRequest, skillReferences);
  const knowledge = useIpcRead(
    transport,
    "SearchKnowledge",
    projectId === null ? null : searchRequest,
    knowledgeReferences,
  );
  const directories = projectId === null ? [skills] : [projects, workflows, skills, knowledge];
  const options = new Map(
    directories
      .flatMap((reading) => (reading.state === "ready" ? reading.data : []))
      .map((reference) => [referenceKey(reference.attachment), reference]),
  );

  return (
    <ModalOverlay
      className="chat-overlay"
      isOpen
      isDismissable
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Modal className="chat-dialog-shell">
        <Dialog className="chat-dialog">
          <Heading slot="title">Ajouter une référence</Heading>
          <SmartField
            label="Rechercher une référence"
            options={[...options].map(([value, reference]) => ({
              value,
              label: reference.label,
              description: reference.description,
              keywords: [reference.attachment.id, ...(reference.keywords ?? [])],
            }))}
            value=""
            loading={directories.some((reading) => reading.state === "loading")}
            emptyMessage="Aucune référence lisible pour ce projet."
            placeholder="Projet, workflow, compétence, document…"
            onInputChange={setInput}
            onValueChange={(value) => {
              const reference = options.get(value);
              if (reference) onSelect(reference);
            }}
          />
          {directories.some((reading) => reading.state === "error") ? (
            <p className="chat-muted" role="status">
              Une partie des références est indisponible.
            </p>
          ) : null}
          <Button className="control-button" onPress={onClose}>
            Fermer
          </Button>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
