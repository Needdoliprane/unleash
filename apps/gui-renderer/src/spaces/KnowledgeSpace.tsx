// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import { decodeWorkspaceDiffOutcome } from "../ipc/connectedProjections";
import type {
  DiffDocument,
  GuiQueryInput,
  MarkdownDocumentAst,
  TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type KnowledgeRow = {
  readonly id: string;
  readonly title: string;
  readonly freshness: string;
  readonly kind: string;
};

type WorktreeEntry = {
  readonly path: string;
  readonly branchRef: string;
  readonly dirty: string;
};

type ResourceCategory =
  "technical_resource" | "skill" | "role" | "automation" | "function" | "api" | "contract";

function decodeKnowledge(value: unknown): KnowledgeRow[] {
  return decodeRecordList(value, ["entries", "items", "results"]).map((rec, idx) => ({
    id: readString(rec, "entry_id", readString(rec, "id", `kn-${String(idx)}`)),
    title: readString(rec, "title", "Entrée connaissance"),
    freshness: readString(rec, "freshness", "valid"),
    kind: readString(rec, "kind", "document"),
  }));
}

function decodeWorktrees(value: unknown): WorktreeEntry[] {
  return decodeRecordList(value, ["items", "worktrees"]).map((rec, idx) => ({
    path: readString(rec, "path", `wt-${String(idx)}`),
    branchRef: readString(rec, "branch_ref", "HEAD détachée"),
    dirty: readString(rec, "dirty", "unknown"),
  }));
}

function decodeResources(value: unknown) {
  return decodeRecordList(value, ["resources", "items"]).map((rec, idx) => ({
    id: readString(rec, "resource_id", `res-${String(idx)}`),
    title: readString(rec, "title", readString(rec, "path", "Ressource")),
    source: readString(rec, "source", "local"),
  }));
}

export function KnowledgeSpace({
  transport,
  diff: providedDiff,
  reportAst: providedAst,
  demoMode = false,
  daemonReady = true,
}: {
  transport: TransportAdapter;
  diff?: DiffDocument | null;
  reportAst?: MarkdownDocumentAst | null;
  demoMode?: boolean;
  daemonReady?: boolean;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [searchQuery, setSearchQuery] = useState("");
  const [intentCategory, setIntentCategory] = useState<ResourceCategory>("technical_resource");
  const [intentSummary, setIntentSummary] = useState("Vérifier provenance ADR-09");
  const [decisionJustification, setDecisionJustification] = useState(
    "Ressource absente après recherche exhaustive",
  );
  const [declaredIntent, setDeclaredIntent] = useState<{
    readonly id: string;
    readonly revision: number;
  } | null>(null);
  const [lastQueryId, setLastQueryId] = useState<string | null>(null);
  const demoDiff = useMemo(() => (demoMode ? buildTenThousandLineDiff(40) : null), [demoMode]);
  const demoAst = useMemo(() => (demoMode ? buildInitialReportAst() : null), [demoMode]);

  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;
  const activeRepoId = projectsDir.selectedProject?.repositories[0]?.repoId ?? null;

  const searchReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeProject
        ? { project_id: activeProject, payload: { query: searchQuery } }
        : null,
    [activeProject, daemonReady, searchQuery],
  );
  const scopedReq = useMemo<GuiQueryInput | null>(
    () => (daemonReady && activeProject ? { project_id: activeProject, payload: {} } : null),
    [activeProject, daemonReady],
  );
  const worktreesReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeProject && activeRepoId
        ? { project_id: activeProject, payload: { repo_id: activeRepoId } }
        : null,
    [activeProject, activeRepoId, daemonReady],
  );
  const diffReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && !demoMode && providedDiff === undefined && activeProject && activeRepoId
        ? { project_id: activeProject, payload: { repo_id: activeRepoId } }
        : null,
    [activeProject, activeRepoId, daemonReady, demoMode, providedDiff],
  );

  const knowledgeRead = useIpcRead(
    transport,
    "SearchKnowledge",
    searchReq,
    decodeKnowledge,
    attempt,
  );
  const worktreesRead = useIpcRead(
    transport,
    "ListWorktrees",
    worktreesReq,
    decodeWorktrees,
    attempt,
  );
  const resourcesRead = useIpcRead(
    transport,
    "BrowseResources",
    scopedReq,
    decodeResources,
    attempt,
  );
  const decodeDiffForProject = useCallback(
    (value: unknown) =>
      decodeWorkspaceDiffOutcome(value, projectsDir.selectedProject?.name ?? null),
    [projectsDir.selectedProject?.name],
  );
  const diffRead = useIpcRead(
    transport,
    "GetWorkspaceDiff",
    diffReq,
    decodeDiffForProject,
    attempt,
  );
  const diffOutcome = diffRead.state === "ready" ? diffRead.data : null;

  const effectiveDiff =
    providedDiff !== undefined
      ? providedDiff
      : diffOutcome?.kind === "diff"
        ? diffOutcome.diff
        : demoDiff;
  const effectiveAst = providedAst !== undefined ? providedAst : demoAst;

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (op, receipt) => {
    if (op === "DeclareWorkIntent") {
      setDeclaredIntent({
        id: receipt.aggregate_id,
        revision: receipt.new_revision > 0 ? receipt.new_revision : 1,
      });
    }
    if (op === "DiscoverResources") {
      setLastQueryId(receipt.aggregate_id);
    }
    refresh();
  });

  return (
    <section className="space-stack" aria-labelledby={headingId}>
      <section className="panel-card space-panel">
        <div className="panel-header">
          <div>
            <h2 id={headingId} className="panel-title">
              Connaissance, Provenance, Dépôts Git &amp; Diffs
            </h2>
            <p className="space-subtitle">
              Index de connaissance, fraîcheur explicite, reçus DiscoveryReceipt, worktrees et
              ressources documentaires liées.
            </p>
          </div>
          <div className="header-meta">
            <input
              aria-label="Rechercher dans la connaissance"
              className="control-input"
              placeholder="Symbole, ADR, document…"
              value={searchQuery}
              onChange={(e) => {
                setSearchQuery(e.currentTarget.value);
              }}
            />
            <Button className="control-button" onPress={refresh}>
              Actualiser index
            </Button>
          </div>
        </div>

        <div className="space-grid">
          <section className="space-subcard" aria-label="Index de connaissance et fraîcheur">
            <h3>Index de connaissance &amp; provenance</h3>
            {!activeProject ? (
              <p className="space-empty-note">Aucun projet actif sélectionné.</p>
            ) : (
              <>
                <QueryStateView
                  reading={knowledgeRead}
                  emptyCheck={(items) => items.length === 0}
                  emptyLabel="Aucun résultat de connaissance dans ce scope."
                  onRetry={refresh}
                >
                  {(entries) => (
                    <ul className="space-list">
                      {entries.map((entry) => (
                        <li key={entry.id} className="space-list-row">
                          <div className="space-inline-badge">
                            <strong>{entry.title}</strong>
                            <span className="badge mono">{entry.kind}</span>
                          </div>
                          <span
                            className={`badge ${
                              entry.freshness === "stale" ? "badge-attention" : "badge-success"
                            }`}
                          >
                            {entry.freshness}
                          </span>
                        </li>
                      ))}
                    </ul>
                  )}
                </QueryStateView>

                <h4 className="space-mt-3">Ressources connectées</h4>
                <QueryStateView
                  reading={resourcesRead}
                  emptyCheck={(items) => items.length === 0}
                  emptyLabel="Aucune ressource documentaire liée."
                  onRetry={refresh}
                >
                  {(resources) => (
                    <ul className="space-list">
                      {resources.map((res) => (
                        <li key={res.id} className="space-list-row">
                          <span>{res.title}</span>
                          <span className="badge">{res.source}</span>
                        </li>
                      ))}
                    </ul>
                  )}
                </QueryStateView>
              </>
            )}
          </section>

          <section className="space-subcard" aria-label="Dépôts Git et worktrees liés">
            <h3>Dépôts Git &amp; Worktrees observés</h3>
            {!activeProject || !activeRepoId ? (
              <p className="space-empty-note">
                Aucun dépôt rattaché au projet actif (un projet généraliste n&apos;impose pas Git).
              </p>
            ) : (
              <QueryStateView
                reading={worktreesRead}
                emptyCheck={(items) => items.length === 0}
                emptyLabel="Aucun worktree Git actif pour ce dépôt."
                onRetry={refresh}
              >
                {(worktrees) => (
                  <ul className="space-list">
                    {worktrees.map((wt) => (
                      <li key={wt.path} className="space-list-row">
                        <div>
                          <strong className="mono">{wt.path}</strong>
                          <div className="mono space-muted">{wt.branchRef}</div>
                        </div>
                        <span className="badge">{wt.dirty}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </QueryStateView>
            )}
          </section>
        </div>

        <div className="space-form-grid">
          <label className="space-field">
            <span>Catégorie de ressource</span>
            <select
              className="control-input mono"
              value={intentCategory}
              onChange={(e) => {
                const v = e.currentTarget.value as ResourceCategory;
                setIntentCategory(v);
              }}
            >
              <option value="technical_resource">technical_resource</option>
              <option value="skill">skill</option>
              <option value="role">role</option>
              <option value="automation">automation</option>
              <option value="function">function</option>
              <option value="api">api</option>
              <option value="contract">contract</option>
            </select>
          </label>
          <label className="space-field">
            <span>Intention de travail / objectif</span>
            <input
              className="control-input"
              value={intentSummary}
              onChange={(e) => {
                setIntentSummary(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Justification décision DiscoveryReceipt</span>
            <input
              className="control-input"
              value={decisionJustification}
              onChange={(e) => {
                setDecisionJustification(e.currentTarget.value);
              }}
            />
          </label>
        </div>

        <div className="space-actions space-mt-2">
          <Button
            className="control-button"
            isDisabled={!activeProject || !intentSummary.trim()}
            onPress={() => {
              if (!activeProject || !intentSummary.trim()) {
                return;
              }
              void cmd.submit("DeclareWorkIntent", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  category: intentCategory,
                  objective: intentSummary.trim(),
                  mission_id: null,
                  constraints: [],
                  deadline_at: null,
                },
              });
            }}
          >
            Déclarer intention (DeclareWorkIntent)
          </Button>
          <Button
            className="control-button control-button-primary"
            isDisabled={
              !activeProject || !declaredIntent || !(searchQuery.trim() || intentSummary.trim())
            }
            onPress={() => {
              if (!activeProject || !declaredIntent) {
                return;
              }
              const queryText = searchQuery.trim() || intentSummary.trim();
              void cmd.submit("DiscoverResources", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  intent_id: declaredIntent.id,
                  intent_revision: declaredIntent.revision,
                  resource_kinds: [intentCategory],
                  query: queryText,
                  scope: {
                    project_id: activeProject,
                    repo_ids: activeRepoId ? [activeRepoId] : [],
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
            Lancer découverte (DiscoverResources)
          </Button>
          <Button
            className="control-button"
            isDisabled={
              !activeProject || !declaredIntent || !lastQueryId || !decisionJustification.trim()
            }
            onPress={() => {
              if (!activeProject || !declaredIntent || !lastQueryId) {
                return;
              }
              void cmd.submit("RecordDiscoveryDecision", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  intent_id: declaredIntent.id,
                  intent_revision: declaredIntent.revision,
                  query_ids: [lastQueryId],
                  purpose: "pre_creation",
                  decision: "create",
                  strategy: "new",
                  candidate_ids: [],
                  justification: decisionJustification.trim(),
                  target_resource_id: null,
                  target_version_ref: null,
                  supersedes_receipt_id: null,
                  creation_use_id: null,
                  expected_catalog_revision: 0,
                },
              });
            }}
          >
            Décision create/new (RecordDiscoveryDecision)
          </Button>
        </div>

        <CommandFeedbackBox
          state={cmd.state}
          testId="knowledge-command-feedback"
          onRetryPreserved={() => {
            void cmd.retryPreserved();
          }}
          onInspectReceipt={() => {
            void cmd.inspectReceipt();
          }}
        />

        <ParityOperationDrawer
          spaceId="knowledge"
          transport={transport}
          projectId={activeProject}
          defaultAggregateId={declaredIntent?.id ?? null}
        />
      </section>

      <DiffAndReportPanel
        diff={effectiveDiff}
        reportAst={effectiveAst}
        diffErrorLabel={
          providedDiff === undefined && !demoMode && diffRead.state === "error"
            ? `Diff indisponible${diffRead.code ? ` (${diffRead.code})` : ""}`
            : null
        }
        diffBadgeLabel={diffOutcome?.kind === "empty" ? "Aucun changement" : undefined}
        diffSubtitle={
          diffOutcome?.kind === "empty" ? "Comparaison Git / worktree à jour" : undefined
        }
        diffEmptyLabel={
          diffOutcome?.kind === "empty"
            ? diffOutcome.emptyLabel
            : "Aucun diff Git disponible pour ce projet."
        }
        reportEmptyLabel="Aucun rapport sélectionné dans l'espace Connaissance."
      />
    </section>
  );
}
