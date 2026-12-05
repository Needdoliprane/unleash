// SPDX-License-Identifier: Apache-2.0

import { Button } from "react-aria-components";
import { WorkflowIcon } from "./WorkflowGraph";
import "./workflowSpaces.css";

export function WorkflowStartChoices({
  onIntent,
  onTemplate,
}: {
  onIntent: () => void;
  onTemplate: () => void;
}) {
  return (
    <div className="workflow-start-grid">
      <Button className="workflow-start-card workflow-start-primary" onPress={onIntent}>
        <span className="workflow-start-icon">
          <WorkflowIcon kind="choice" />
        </span>
        <span>
          <strong>Décrire ce que je veux automatiser</strong>
          <span className="workflow-start-description">
            Écrivez votre objectif et examinez les étapes proposées.
          </span>
        </span>
        <span className="workflow-start-arrow" aria-hidden="true">
          →
        </span>
      </Button>
      <Button className="workflow-start-card" onPress={onTemplate}>
        <span className="workflow-start-icon">
          <WorkflowIcon kind="sequence" />
        </span>
        <span>
          <strong>Partir d’un modèle prêt à l’emploi</strong>
          <span className="workflow-start-description">
            Travaillez à partir d’un exemple et choisissez vos données.
          </span>
        </span>
        <span className="workflow-start-arrow" aria-hidden="true">
          →
        </span>
      </Button>
    </div>
  );
}
