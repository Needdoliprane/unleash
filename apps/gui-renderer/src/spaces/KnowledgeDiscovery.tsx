// SPDX-License-Identifier: Apache-2.0

import { useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { TransportAdapter } from "../ipc/types";
import { CatalogDetails, CatalogSteps } from "./catalogPresentation";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  asOptionalRecord,
  readOptionalNumber,
  useSpaceCommand,
} from "./shared";

const categories = [
  { value: "technical_resource", label: "Ressource technique" },
  { value: "skill", label: "Compétence" },
  { value: "role", label: "Rôle" },
  { value: "automation", label: "Automatisation" },
  { value: "function", label: "Fonction" },
  { value: "api", label: "API" },
  { value: "contract", label: "Contrat" },
];

export function KnowledgeDiscovery({
  transport,
  activeProject,
  searchQuery,
  onChange,
}: {
  transport: TransportAdapter;
  activeProject: string | null;
  activeRepoId?: string | null;
  searchQuery: string;
  onChange: () => void;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const [category, setCategory] = useState("technical_resource");
  const [objectiveInput, setObjectiveInput] = useState<string | null>(null);
  const [justification, setJustification] = useState("");
  const [intent, setIntent] = useState<{
    id: string;
    revision: number;
    category: string;
    objective: string;
  } | null>(null);
  const [queryId, setQueryId] = useState<string | null>(null);
  const [catalogRevision, setCatalogRevision] = useState<number>(0);
  const [loadingCatalogRevision, setLoadingCatalogRevision] = useState(false);
  const submittedIntent = useRef<{ category: string; objective: string } | null>(null);
  const objective = objectiveInput ?? searchQuery;

  const command = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "DeclareWorkIntent" && submittedIntent.current) {
      setIntent({
        id: receipt.aggregate_id,
        revision: receipt.new_revision,
        ...submittedIntent.current,
      });
      setQueryId(null);
      setCatalogRevision(0);
    }
    if (operation === "DiscoverResources") {
      setQueryId(receipt.aggregate_id);
      setCatalogRevision(0);
      if (activeProject) {
        setLoadingCatalogRevision(true);
        const resultRef = receipt.result_ref ?? `discovery-query:${receipt.aggregate_id}`;
        void transport
          .executeQuery("GetCommandReceipt", {
            project_id: activeProject,
            payload: { command_id: receipt.command_id, result_ref: resultRef },
          })
          .then((resp) => {
            const page = asOptionalRecord(resp.result);
            const rev = page ? readOptionalNumber(page, "catalog_revision") : null;
            if (rev !== null && Number.isInteger(rev) && rev >= 0) {
              setCatalogRevision(rev);
            }
          })
          .catch(() => {
            // Fallback sûr à 0 si le transport de test ne renvoie pas de reçu détaillé
          })
          .finally(() => {
            setLoadingCatalogRevision(false);
          });
      }
    }
    onChange();
  });
  const busy = command.state.kind === "submitting";
  const locked = readOnlySession || busy;

  return (
    <>
      {activeProject ? (
        <CatalogDetails title="Découvrir une ressource">
          <CatalogSteps
            label="Étapes de recherche de ressources"
            labels={["Objectif", "Recherche", "Décision"]}
            activeStep={queryId ? 2 : intent ? 1 : 0}
          />
          <div className="catalog-fields">
            <SmartField
              label="Catégorie de ressource"
              options={categories}
              value={category}
              onValueChange={(value) => {
                setCategory(value || "technical_resource");
              }}
              disabled={busy}
            />
            <label className="space-field">
              <span>Objectif</span>
              <input
                className="control-input"
                placeholder="Ex. trouver un modèle de rapport"
                value={objective}
                disabled={busy}
                onChange={(event) => {
                  setObjectiveInput(event.currentTarget.value);
                }}
              />
            </label>
          </div>
          <div className="space-actions">
            <Button
              className={intent ? "control-button" : "control-button control-button-primary"}
              isDisabled={locked || !objective.trim()}
              onPress={() => {
                if (locked) return;
                const requested = { category, objective: objective.trim() };
                submittedIntent.current = requested;
                void command.submit("DeclareWorkIntent", {
                  projectId: activeProject,
                  payload: { ...requested, mission_id: null, constraints: [], deadline_at: null },
                });
              }}
            >
              Enregistrer l’objectif
            </Button>
            {intent ? (
              <Button
                className="control-button control-button-primary"
                isDisabled={locked}
                onPress={() => {
                  if (locked) return;
                  void command.submit("DiscoverResources", {
                    projectId: activeProject,
                    payload: {
                      intent_id: intent.id,
                      intent_revision: intent.revision,
                      resource_kinds: [intent.category],
                      query: searchQuery.trim() || intent.objective,
                      scope: {
                        project_id: activeProject,
                        repo_ids: [],
                        source_binding_ids: [],
                        registry_scopes: ["project"],
                      },
                      consumer_context_ref: null,
                      include_unmerged: false,
                      required_freshness: "current_or_explicitly_partial",
                      limit: 25,
                    },
                  });
                }}
              >
                Lancer la recherche
              </Button>
            ) : null}
          </div>
          {intent && queryId ? (
            <div className="catalog-stack">
              <label className="space-field">
                <span>Motif de création</span>
                <input
                  className="control-input"
                  value={justification}
                  placeholder="Expliquez pourquoi une nouvelle ressource est nécessaire"
                  onChange={(event) => {
                    setJustification(event.currentTarget.value);
                  }}
                />
              </label>
              <div className="space-actions">
                <Button
                  className="control-button"
                  isDisabled={locked || loadingCatalogRevision || !justification.trim()}
                  onPress={() => {
                    if (locked) return;
                    void command.submit("RecordDiscoveryDecision", {
                      projectId: activeProject,
                      payload: {
                        intent_id: intent.id,
                        intent_revision: intent.revision,
                        query_ids: [queryId],
                        purpose: "pre_creation",
                        decision: "create",
                        strategy: "new",
                        candidate_ids: [],
                        justification: justification.trim(),
                        target_resource_id: null,
                        target_version_ref: null,
                        supersedes_receipt_id: null,
                        creation_use_id: null,
                        expected_catalog_revision: catalogRevision,
                      },
                    });
                  }}
                >
                  Consigner la création d’une ressource
                </Button>
              </div>
            </div>
          ) : null}
        </CatalogDetails>
      ) : null}
      <CommandFeedbackBox
        state={command.state}
        testId="knowledge-command-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
      <ParityOperationDrawer
        spaceId="knowledge"
        transport={transport}
        projectId={activeProject}
        defaultAggregateId={intent?.id ?? null}
      />
    </>
  );
}
