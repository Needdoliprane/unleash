// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { SmartField } from "../components/SmartField";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import { decodeWorkspaceDiffOutcome } from "../ipc/connectedProjections";
import type {
  DiffDocument,
  GuiQueryInput,
  MarkdownDocumentAst,
  TransportAdapter,
} from "../ipc/types";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { useIpcRead } from "../ipc/useIpcRead";
import { KnowledgeDiscovery } from "./KnowledgeDiscovery";
import { KnowledgeIndexAction } from "./KnowledgeIndexAction";
import "./explorationV2.css";
import {
  CatalogDetails,
  CatalogHeader,
  CatalogMeta,
  CatalogStatus,
  branchLabel,
  dateLabel,
  fileLabel,
} from "./catalogPresentation";
import {
  QueryStateView,
  asOptionalRecord,
  decodeRecordList,
  readOptionalNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
} from "./shared";

const kindLabels: Readonly<Record<string, string>> = {
  document: "Document",
  symbol: "Symbole",
  relation: "Relation",
  snapshot: "Version capturée",
  artifact: "Espace de travail",
};
const kindOptions = [
  { value: "all", label: "Tous les types" },
  ...Object.entries(kindLabels).map(([value, label]) => ({ value, label })),
];

function knowledgeDisplayTitle(title: string, sourceKind: string | null): string {
  const trimmed = title.trim();
  if (sourceKind === "discovery_receipt") {
    if (trimmed === "create") return "Décision de création consignée";
    if (trimmed === "reuse") return "Décision de réutilisation consignée";
    return "Décision de découverte consignée";
  }
  if (trimmed.startsWith("/")) {
    const base = trimmed.split("/").filter(Boolean).at(-1);
    if (base) return `Dépôt local · ${base}`;
  }
  return trimmed || "Entrée sans titre";
}

const SAFE_AIFM_DOC_ID_RE = /^[A-Za-z0-9._-]{2,128}$/;
const SOURCE_REF_AIFM_DOC_RE = /^(?:aifm_doc:|aifm:\/\/docs?\/)([A-Za-z0-9._-]{2,128})$/;

function extractAifmDocId(
  record: Record<string, unknown>,
  provenance: Record<string, unknown> | null,
  sourceRef: string | null,
): string | null {
  const direct =
    readOptionalString(record, "aifm_doc_id") ??
    (provenance ? readOptionalString(provenance, "aifm_doc_id") : null);
  if (direct && SAFE_AIFM_DOC_ID_RE.test(direct.trim())) {
    return direct.trim();
  }
  if (sourceRef) {
    const match = SOURCE_REF_AIFM_DOC_RE.exec(sourceRef.trim());
    if (match?.[1]) {
      return match[1];
    }
  }
  return null;
}

function decodeKnowledge(value: unknown) {
  const page = asOptionalRecord(value);
  return {
    entries: decodeRecordList(value, ["entries", "items", "results"]).map((record, index) => {
      const provenance = asOptionalRecord(record.provenance);
      const source = provenance
        ? readOptionalString(provenance, "source_ref")
        : readOptionalString(record, "provenance_ref");
      return {
        id: readString(record, "entry_id", readString(record, "id", String(index))),
        title: readString(record, "title", "Entrée sans titre"),
        freshness: readString(record, "freshness", "unknown"),
        kind: readString(record, "kind", "document"),
        confidence: readOptionalString(record, "confidence"),
        source,
        sourceKind: provenance ? readOptionalString(provenance, "source_kind") : null,
        digest: provenance ? readOptionalString(provenance, "digest") : null,
        observedAt: provenance ? readOptionalNumber(provenance, "observed_at_ms") : null,
        aifmDocId: extractAifmDocId(record, provenance, source),
      };
    }),
    freshness: page ? readOptionalString(page, "freshness_status") : null,
    coverage: page ? readOptionalString(page, "coverage_status") : null,
    limitations:
      page && Array.isArray(page.limitations)
        ? page.limitations.filter((item): item is string => typeof item === "string")
        : [],
    nextCursor: page ? readOptionalString(page, "next_cursor") : null,
  };
}

function decodeWorktrees(value: unknown) {
  return decodeRecordList(value, ["items", "worktrees"]).map((record, index) => ({
    path: readString(record, "path", String(index)),
    branch: readString(record, "branch_ref", "Sans branche"),
    dirty: readString(record, "dirty", "unknown"),
  }));
}

function decodeResources(value: unknown) {
  return decodeRecordList(value, ["resources", "items"]).map((record, index) => ({
    id: readString(record, "resource_id", String(index)),
    title: readString(record, "title", readString(record, "path", "Ressource")),
    source: readString(record, "provider_kind", readString(record, "source", "")),
    access: readOptionalString(record, "access_state"),
  }));
}

function IndexStatus({ data }: { data: ReturnType<typeof decodeKnowledge> }) {
  if (data.freshness === "unavailable" || data.coverage === "unavailable")
    return <CatalogStatus label="Index indisponible" tone="attention" />;
  if (data.freshness === "stale")
    return <CatalogStatus label="Index à actualiser" tone="attention" />;
  if (data.coverage === "partial") return <CatalogStatus label="Index partiel" tone="attention" />;
  if (data.freshness === "fresh") return <CatalogStatus label="Index à jour" tone="success" />;
  return <CatalogStatus label="Fraîcheur de l’index inconnue" />;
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
  const { scribePublicUrl } = useRuntimeContext();
  const [attempt, setAttempt] = useState(0);
  const [resourcesOpen, setResourcesOpen] = useState(false);
  const [search, setSearch] = useState({ query: "", kind: "all", cursor: null as string | null });
  const { query, kind, cursor } = search;
  const demoDiff = useMemo(() => (demoMode ? buildTenThousandLineDiff(40) : null), [demoMode]);
  const demoAst = useMemo(() => (demoMode ? buildInitialReportAst() : null), [demoMode]);
  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;
  const activeRepoId = projectsDir.selectedWorkspaceId
    ? projectsDir.selectedWorkspaceRepoId
    : (projectsDir.selectedProject?.repositories[0]?.repoId ?? null);

  const searchReq = useMemo<GuiQueryInput | null>(
    () =>
      daemonReady && activeProject
        ? {
            project_id: activeProject,
            payload: {
              query: query.trim(),
              ...(kind !== "all" ? { kinds: [kind] } : {}),
              ...(cursor ? { opaque_cursor: cursor } : {}),
            },
          }
        : null,
    [activeProject, cursor, daemonReady, kind, query],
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
  const contextWorktreeId = projectsDir.selectedWorktreeId;
  const diffReq = useMemo<GuiQueryInput | null>(
    () =>
      worktreesReq && contextWorktreeId
        ? { ...worktreesReq, payload: { ...worktreesReq.payload, worktree_id: contextWorktreeId } }
        : worktreesReq,
    [contextWorktreeId, worktreesReq],
  );
  const knowledge = useIpcRead(transport, "SearchKnowledge", searchReq, decodeKnowledge, attempt);
  const worktrees = useIpcRead(transport, "ListWorktrees", worktreesReq, decodeWorktrees, attempt);
  const resources = useIpcRead(
    transport,
    "BrowseResources",
    resourcesOpen ? scopedReq : null,
    decodeResources,
    attempt,
  );
  const decodeDiff = useCallback(
    (value: unknown) =>
      decodeWorkspaceDiffOutcome(value, projectsDir.selectedProject?.name ?? null),
    [projectsDir.selectedProject?.name],
  );
  const diffRead = useIpcRead(
    transport,
    "GetWorkspaceDiff",
    demoMode || providedDiff !== undefined ? null : diffReq,
    decodeDiff,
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
    setAttempt((number) => number + 1);
  }, []);
  const knowledgeData = knowledge.state === "ready" ? knowledge.data : knowledge.previousData;
  const suggestions = [...new Set(knowledgeData?.entries.map((item) => item.title))].map(
    (title) => ({ value: title, label: title }),
  );

  return (
    <section className="catalog-page exploration-page knowledge-page" aria-labelledby={headingId}>
      <CatalogHeader
        id={headingId}
        title="Connaissances"
        description="Retrouvez les documents et ressources de votre projet."
        actions={
          activeProject && knowledgeData ? (
            <KnowledgeIndexAction
              key={activeProject}
              transport={transport}
              projectId={activeProject}
              unavailable={
                knowledgeData.freshness === "unavailable" ||
                knowledgeData.coverage === "unavailable"
              }
              disabled={!daemonReady}
              onChange={refresh}
            />
          ) : undefined
        }
      />
      {!activeProject ? (
        <div className="catalog-empty">
          Sélectionnez un projet pour parcourir ses connaissances.
        </div>
      ) : (
        <div className="catalog-layout">
          <section className="catalog-pane" aria-label="Index de connaissance et fraîcheur">
            <div className="catalog-search">
              <SmartField
                label="Rechercher dans la connaissance"
                placeholder="Document, symbole ou ressource"
                allowCustomValue
                options={suggestions}
                value={query}
                onValueChange={(value) => {
                  setSearch((previous) => ({ ...previous, query: value, cursor: null }));
                }}
              />
              <SmartField
                label="Type de résultat"
                options={kindOptions}
                value={kind}
                onValueChange={(value) => {
                  setSearch((previous) => ({ ...previous, kind: value || "all", cursor: null }));
                }}
              />
            </div>
            <div className="space-actions">
              {knowledge.state === "ready" ? <IndexStatus data={knowledge.data} /> : null}
              <Button className="control-button" onPress={refresh}>
                Actualiser les résultats
              </Button>
            </div>
            <QueryStateView
              reading={knowledge}
              emptyCheck={() => false}
              emptyLabel=""
              loadingLabel="Recherche en cours…"
              errorLabel="Impossible de charger l’index."
              onRetry={refresh}
            >
              {(data) => (
                <>
                  {data.entries.length > 0 ? (
                    <ul className="catalog-list">
                      {data.entries.map((entry) => (
                        <li key={entry.id}>
                          <div className="catalog-row">
                            <div className="catalog-row-name">
                              <strong>
                                {knowledgeDisplayTitle(entry.title, entry.sourceKind)}
                              </strong>
                              <span className="catalog-caption">
                                {kindLabels[entry.kind] ?? entry.kind}
                              </span>
                            </div>
                            <CatalogStatus
                              label={
                                entry.freshness === "fresh"
                                  ? "À jour"
                                  : entry.freshness === "stale"
                                    ? "À vérifier"
                                    : "Fraîcheur inconnue"
                              }
                              tone={
                                entry.freshness === "fresh"
                                  ? "success"
                                  : entry.freshness === "stale"
                                    ? "attention"
                                    : "neutral"
                              }
                            />
                          </div>
                          {scribePublicUrl && entry.aifmDocId ? (
                            <div className="space-actions">
                              <a
                                className="control-button"
                                data-testid="knowledge-scribe-link"
                                href={`${scribePublicUrl}#doc/${encodeURIComponent(entry.aifmDocId)}`}
                                target="_blank"
                                rel="noopener noreferrer"
                              >
                                Ouvrir dans Scribe
                              </a>
                            </div>
                          ) : null}
                          <CatalogDetails title="Provenance">
                            <CatalogMeta
                              rows={[
                                ["Source", entry.source],
                                ...(entry.title.startsWith("/") && entry.title !== entry.source
                                  ? ([["Chemin complet", entry.title]] as [string, string][])
                                  : []),
                                ["Type de source", entry.sourceKind],
                                [
                                  "Observée le",
                                  entry.observedAt === null ? null : dateLabel(entry.observedAt),
                                ],
                                ["Confiance", entry.confidence],
                              ]}
                            />
                            <CatalogDetails title="Détails techniques">
                              <CatalogMeta
                                rows={[
                                  ["Identifiant", entry.id],
                                  ["Empreinte", entry.digest],
                                ]}
                              />
                            </CatalogDetails>
                          </CatalogDetails>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <p className="catalog-empty">
                      {data.freshness === "unavailable" || data.coverage === "unavailable"
                        ? "La recherche sera disponible quand l’index sera prêt."
                        : data.coverage === "partial" ||
                            data.coverage === "stale" ||
                            data.freshness === "stale"
                          ? "Aucun résultat dans la partie consultable de l’index."
                          : query
                            ? "Aucun résultat pour cette recherche."
                            : "Aucune connaissance indexée pour ce projet."}
                    </p>
                  )}
                  {data.limitations.length > 0 ? (
                    <CatalogDetails title="Limites de l’index">
                      <ul>
                        {data.limitations.map((entry, index) => (
                          <li key={index}>{entry}</li>
                        ))}
                      </ul>
                    </CatalogDetails>
                  ) : null}
                  {data.nextCursor || cursor ? (
                    <div className="space-actions">
                      {cursor ? (
                        <Button
                          className="control-button"
                          onPress={() => {
                            setSearch((p) => ({ ...p, cursor: null }));
                          }}
                        >
                          Première page
                        </Button>
                      ) : null}
                      {data.nextCursor ? (
                        <Button
                          className="control-button"
                          onPress={() => {
                            setSearch((p) => ({ ...p, cursor: data.nextCursor }));
                          }}
                        >
                          Page suivante
                        </Button>
                      ) : null}
                    </div>
                  ) : null}
                </>
              )}
            </QueryStateView>
          </section>

          <aside className="catalog-pane" aria-label="Sources du projet">
            <h3>Sources du projet</h3>
            <details
              className="catalog-details"
              onToggle={(event) => {
                setResourcesOpen(event.currentTarget.open);
              }}
            >
              <summary>Documents connectés</summary>
              {resources.state === "error" && resources.code === "CapabilityDenied" ? (
                <>
                  <p>
                    Aucun connecteur documentaire actif ou accès restreint pour cette session.
                    Connectez un compte dans « Connecteurs » pour parcourir vos documents.
                  </p>
                  <CatalogDetails title="Détails techniques">
                    <p>CapabilityDenied · BrowseResources</p>
                  </CatalogDetails>
                </>
              ) : (
                <QueryStateView
                  reading={resources}
                  emptyCheck={(items) => items.length === 0}
                  emptyLabel="Aucun document connecté à ce projet."
                  errorLabel="Impossible de consulter les documents connectés."
                  onRetry={refresh}
                >
                  {(items) => (
                    <ul className="catalog-list">
                      {items.map((item) => (
                        <li key={item.id} className="catalog-row">
                          <strong>{item.title}</strong>
                          <span className="catalog-caption">{item.source}</span>
                          {item.access ? (
                            <CatalogDetails title="Accès">
                              <p>{item.access}</p>
                            </CatalogDetails>
                          ) : null}
                        </li>
                      ))}
                    </ul>
                  )}
                </QueryStateView>
              )}
            </details>
            {activeRepoId ? (
              <CatalogDetails title="Dépôt Git et copies de travail">
                <QueryStateView
                  reading={worktrees}
                  emptyCheck={(items) => items.length === 0}
                  emptyLabel="Aucune copie Git observée."
                  errorLabel="Impossible d’observer le dépôt Git."
                  onRetry={refresh}
                >
                  {(items) => (
                    <ul className="catalog-list">
                      {items.map((item) => (
                        <li key={item.path} className="catalog-row">
                          <div className="catalog-row-name">
                            <strong>{fileLabel(item.path)}</strong>
                            <span className="catalog-caption">{branchLabel(item.branch)}</span>
                          </div>
                          <CatalogStatus
                            label={
                              item.dirty === "clean"
                                ? "Propre"
                                : item.dirty === "dirty"
                                  ? "Modifications locales"
                                  : "État inconnu"
                            }
                          />
                          <CatalogDetails title="Chemin">
                            <p>{item.path}</p>
                          </CatalogDetails>
                        </li>
                      ))}
                    </ul>
                  )}
                </QueryStateView>
              </CatalogDetails>
            ) : (
              <p className="catalog-caption">Aucun dépôt Git dans la sélection actuelle.</p>
            )}
            {activeRepoId || effectiveDiff || effectiveAst ? (
              <CatalogDetails title="Comparer les modifications">
                <DiffAndReportPanel
                  mode={effectiveAst ? "both" : "diff"}
                  diff={effectiveDiff}
                  reportAst={effectiveAst}
                  diffErrorLabel={
                    providedDiff === undefined && !demoMode && diffRead.state === "error"
                      ? "Impossible de comparer les modifications."
                      : null
                  }
                  diffBadgeLabel={diffOutcome?.kind === "empty" ? "Aucun changement" : undefined}
                  diffEmptyLabel={
                    diffOutcome?.kind === "empty"
                      ? diffOutcome.emptyLabel
                      : "Aucune comparaison visible pour ce dépôt."
                  }
                />
              </CatalogDetails>
            ) : null}
          </aside>
        </div>
      )}
      {!activeProject && (effectiveDiff || effectiveAst) ? (
        <CatalogDetails title="Comparer les modifications">
          <DiffAndReportPanel diff={effectiveDiff} reportAst={effectiveAst} />
        </CatalogDetails>
      ) : null}
      <KnowledgeDiscovery
        key={activeProject ?? "no-project"}
        transport={transport}
        activeProject={activeProject}
        activeRepoId={activeRepoId}
        searchQuery={query}
        onChange={refresh}
      />
    </section>
  );
}
