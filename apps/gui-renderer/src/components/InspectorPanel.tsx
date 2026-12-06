import type { AgentNode, TimelineEventItem } from "../ipc/types";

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
        Ouvre la provenance et l&apos;état exact sans quitter la mission.
      </p>

      {selectedAgent ? (
        <div className="inspector-block" data-testid="inspector-agent">
          <h3 className="inspector-heading">Agent sélectionné</h3>
          <ul className="inspector-list mono">
            <li>ID : {selectedAgent.id}</li>
            <li>Nom : {selectedAgent.name}</li>
            <li>Niveau : {selectedAgent.level}</li>
            <li>Rôle : {selectedAgent.role}</li>
            <li>Modèle effectif : {selectedAgent.model}</li>
            <li>État logique : {selectedAgent.logicalState}</li>
            <li>Invocation : {selectedAgent.invocationState}</li>
            {selectedAgent.blockedReason ? (
              <li className="badge badge-danger">Blocage : {selectedAgent.blockedReason}</li>
            ) : null}
          </ul>
        </div>
      ) : null}

      {selectedEvent ? (
        <div className="inspector-block" data-testid="inspector-event">
          <h3 className="inspector-heading">Événement sélectionné</h3>
          <ul className="inspector-list mono">
            <li>Type : {selectedEvent.envelope.event_type}</li>
            <li>Séquence : {selectedEvent.envelope.sequence}</li>
            <li>Stream : {selectedEvent.envelope.stream_id}</li>
            <li>
              Causalité : {selectedEvent.envelope.causation.kind} (
              {selectedEvent.envelope.causation.id})
            </li>
            <li>Command ID : {selectedEvent.envelope.command_id ?? "aucun"}</li>
            <li>Sensibilité : {selectedEvent.envelope.sensitivity}</li>
            <li className="inspector-break-all">Hash : {selectedEvent.envelope.payload_hash}</li>
            <li>Détail : {selectedEvent.summary}</li>
          </ul>
        </div>
      ) : (
        <p className="mono">
          {selectedAgent
            ? "Sélectionnez un événement de la timeline pour inspecter sa causalité."
            : "Sélectionnez un agent logique ou un événement de la timeline pour inspecter sa provenance."}
        </p>
      )}
    </aside>
  );
}
