// SPDX-License-Identifier: Apache-2.0

import { memo } from "react";
import { Button } from "react-aria-components";
import { Flame, GitBranch, Layers, Sparkles } from "lucide-react";
import { WORKFLOW_TIER_PRESETS, type WorkflowTierPresetSpec } from "./workflowTierPresets";

function tierIcon(tierNumber: 1 | 2 | 3 | 4) {
  switch (tierNumber) {
    case 1:
      return <Sparkles size={16} strokeWidth={1.85} aria-hidden="true" />;
    case 2:
      return <GitBranch size={16} strokeWidth={1.85} aria-hidden="true" />;
    case 3:
      return <Layers size={16} strokeWidth={1.85} aria-hidden="true" />;
    case 4:
      return <Flame size={16} strokeWidth={1.85} aria-hidden="true" />;
  }
}

export const WorkflowTierGallery = memo(function WorkflowTierGallery({
  onLoadPreset,
  disabled = false,
  activeWorkflowId = "",
}: {
  readonly onLoadPreset: (preset: WorkflowTierPresetSpec) => void;
  readonly disabled?: boolean;
  readonly activeWorkflowId?: string;
}) {
  return (
    <section
      className="wf-tier-gallery"
      aria-label="Galerie de modèles prêts à l’emploi"
      data-testid="workflow-tier-gallery"
    >
      <div className="wf-tier-gallery-header">
        <div>
          <h4>Modèles prêts à l’emploi (4 paliers)</h4>
          <p className="space-muted">
            Chargez en 1 clic du démarrage 2 étapes jusqu’à la configuration complète 26 étapes.
          </p>
        </div>
      </div>
      <div className="wf-tier-grid">
        {WORKFLOW_TIER_PRESETS.map((preset) => {
          const isCurrent = activeWorkflowId === preset.workflowIdBase;
          return (
            <article
              key={preset.id}
              className={isCurrent ? "wf-tier-card wf-tier-card-active" : "wf-tier-card"}
              data-testid={`tier-preset-card-${preset.id}`}
            >
              <div className="wf-tier-card-top">
                <span className="wf-tier-badge">
                  {tierIcon(preset.tierNumber)}
                  <span>{preset.badge}</span>
                </span>
              </div>
              <strong>{preset.title}</strong>
              <p>{preset.summary}</p>
              <ul className="wf-tier-highlights">
                {preset.highlightPoints.map((point) => (
                  <li key={point}>{point}</li>
                ))}
              </ul>
              <Button
                className="control-button control-button-primary wf-tier-load-btn"
                data-testid={`tier-preset-load-${preset.id}`}
                isDisabled={disabled}
                onPress={() => {
                  onLoadPreset(preset);
                }}
              >
                Charger en 1 clic
              </Button>
            </article>
          );
        })}
      </div>
    </section>
  );
});
