// SPDX-License-Identifier: Apache-2.0

import { Compass } from "lucide-react";
import type { AgentNode, TimelineEventItem } from "../ipc/types";
import { formatEnumLabel } from "../spaces/shared";
import { EmptyState } from "./ui/EmptyState";
import { HumanTime } from "./ui/HumanTime";
import { TechnicalDetails } from "./ui/TechnicalDetails";

type InspectorPanelProps = {
  selectedAgent: AgentNode | null;
  selectedEvent: TimelineEventItem | null;
};

export function InspectorPanel({ selectedAgent, selectedEvent }: InspectorPanelProps) {
  return (
    <aside className="inspector-card" aria-labelledby="inspector-title">
      <h2 id="inspector-title" className="panel-title">
        Inspecteur de détail
      </h2>
      <p className="inspector-lead">
        Consultez la provenance et l’état exact sans quitter votre espace.
      </p>

      {selectedAgent ? (
        <div className="inspector-block" data-testid="inspector-agent">
          <h3 className="inspector-heading">Agent sélectionné</h3>
          <ul className="inspector-list">
            <li>Nom : {selectedAgent.name}</li>
            <li>Niveau : {selectedAgent.level}</li>
            <li>Rôle : {selectedAgent.role}</li>
            <li>Modèle effectif : {selectedAgent.model}</li>
            <li>État logique : {formatEnumLabel(selectedAgent.logicalState)}</li>
            <li>Invocation : {formatEnumLabel(selectedAgent.invocationState)}</li>
            <li>
              Statut :{" "}
              {selectedAgent.blockedReason ? (
                <span className="badge badge-danger">
                  Blocage : {formatEnumLabel(selectedAgent.blockedReason)}
                </span>
              ) : (
                "Opérationnel"
              )}
            </li>
          </ul>
          <TechnicalDetails
            title="Détails techniques"
            entries={[
              { label: "Identifiant agent", value: selectedAgent.id, copyable: true },
              {
                label: "Agent parent",
                value: selectedAgent.parentId ?? "Racine",
                copyable: selectedAgent.parentId !== null,
              },
            ]}
          />
        </div>
      ) : null}

      {selectedEvent ? (
        <div className="inspector-block" data-testid="inspector-event">
          <h3 className="inspector-heading">Événement sélectionné</h3>
          <ul className="inspector-list">
            <li>Type : {formatEnumLabel(selectedEvent.envelope.event_type)}</li>
            <li>Séquence : {selectedEvent.envelope.sequence}</li>
            <li>
              Horodatage : <HumanTime value={selectedEvent.envelope.occurred_at} />
            </li>
            <li>Sensibilité : {formatEnumLabel(selectedEvent.envelope.sensitivity)}</li>
            <li>Détail : {selectedEvent.summary}</li>
          </ul>
          <TechnicalDetails
            title="Détails techniques"
            entries={[
              { label: "Événement", value: selectedEvent.envelope.event_id, copyable: true },
              { label: "Type technique", value: selectedEvent.envelope.event_type },
              { label: "Stream", value: selectedEvent.envelope.stream_id, copyable: true },
              {
                label: "Causalité",
                value: `${selectedEvent.envelope.causation.kind} (${selectedEvent.envelope.causation.id})`,
                copyable: true,
              },
              {
                label: "Commande",
                value: selectedEvent.envelope.command_id ?? "aucune",
                copyable: selectedEvent.envelope.command_id !== null,
              },
              {
                label: "Empreinte SHA-256",
                value: selectedEvent.envelope.payload_hash,
                copyable: true,
              },
            ]}
          />
        </div>
      ) : (
        <EmptyState
          compact
          icon={<Compass size={18} strokeWidth={1.75} />}
          title={selectedAgent ? "Aucun événement sélectionné" : "Aucune sélection active"}
          description={
            selectedAgent
              ? "Sélectionnez un événement dans le journal pour inspecter sa provenance."
              : "Sélectionnez un agent ou un événement pour inspecter ses détails ici."
          }
        />
      )}
    </aside>
  );
}
