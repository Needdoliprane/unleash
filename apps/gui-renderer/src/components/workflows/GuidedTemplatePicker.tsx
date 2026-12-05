// SPDX-License-Identifier: Apache-2.0

import { Button } from "react-aria-components";
import type { Reading } from "../../ipc/useIpcRead";
import { formatEnumLabel, QueryStateView } from "../../spaces/shared";
import { modeBadge } from "./automationLabels";
import type { TemplateRow } from "./guidedSetupViews";

const prerequisiteLabels = new Map([
  ["registered_repository", "Dépôt Git enregistré"],
  ["active_provider_profile", "Profil de modèle actif"],
  ["browser_runtime", "Navigateur configuré"],
  ["published_workflow", "Workflow publié"],
]);

function prerequisiteLabel(reference: string) {
  return prerequisiteLabels.get(reference) ?? formatEnumLabel(reference);
}

export function GuidedTemplatePicker({
  reading,
  selectedId,
  templateSearch,
  onSearch,
  onSelect,
  onRetry,
}: {
  reading: Reading<TemplateRow[]>;
  selectedId: string;
  templateSearch: string;
  onSearch: (value: string) => void;
  onSelect: (id: string) => void;
  onRetry: () => void;
}) {
  const availableTemplates = reading.state === "ready" ? reading.data : reading.previousData;

  return (
    <>
      <h3>Choisir un modèle</h3>
      {availableTemplates && availableTemplates.length > 2 ? (
        <label className="space-field workflow-template-search">
          <span>Rechercher un modèle</span>
          <input
            type="search"
            className="control-input"
            value={templateSearch}
            onChange={(event) => {
              onSearch(event.currentTarget.value);
            }}
          />
        </label>
      ) : null}
      <QueryStateView
        reading={reading}
        emptyCheck={(items) => items.length === 0}
        emptyLabel="Aucun gabarit disponible."
        onRetry={onRetry}
      >
        {(templates) => {
          const query = templateSearch.trim().toLocaleLowerCase("fr");
          const matches = query
            ? templates.filter((template) =>
                `${template.label} ${template.summary}`.toLocaleLowerCase("fr").includes(query),
              )
            : templates;
          if (matches.length === 0)
            return <p className="space-empty-note">Aucun modèle correspondant.</p>;
          const mainTemplate = matches.find((tpl) => tpl.id === selectedId) ?? matches[0];
          const visiblePrimary = query ? matches : mainTemplate ? [mainTemplate] : [];
          const primaryIds = new Set(visiblePrimary.map((tpl) => tpl.id));
          const otherTemplates = matches.filter((tpl) => !primaryIds.has(tpl.id));
          const renderTemplateRow = (tpl: TemplateRow) => {
            const badge = modeBadge(tpl.mode);
            return (
              <li
                key={tpl.id}
                className="space-list-row workflow-template-card"
                data-selected={selectedId === tpl.id}
              >
                <div className="space-row-main">
                  <strong>{tpl.label}</strong>
                  <span className="space-muted">{tpl.summary}</span>
                  {tpl.prerequisites.length > 0 ? (
                    <span className="space-muted">
                      Prérequis · {tpl.prerequisites.map(prerequisiteLabel).join(", ")}
                    </span>
                  ) : null}
                </div>
                <div className="header-meta">
                  <span className={badge.className}>{badge.label}</span>
                  <Button
                    className="control-button"
                    aria-pressed={selectedId === tpl.id}
                    aria-label={`Sélectionner (${tpl.label})`}
                    onPress={() => {
                      onSelect(tpl.id);
                    }}
                  >
                    {selectedId === tpl.id ? "Choisi" : "Choisir"}
                  </Button>
                </div>
              </li>
            );
          };
          return (
            <>
              <ul className="space-list">{visiblePrimary.map(renderTemplateRow)}</ul>
              {otherTemplates.length > 0 ? (
                <details className="q20-tech-details" data-testid="q20-other-templates">
                  <summary>Autres gabarits disponibles ({String(otherTemplates.length)})</summary>
                  <ul className="space-list space-mt-2">{otherTemplates.map(renderTemplateRow)}</ul>
                </details>
              ) : null}
            </>
          );
        }}
      </QueryStateView>
    </>
  );
}
