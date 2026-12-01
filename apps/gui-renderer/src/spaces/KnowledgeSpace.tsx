// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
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
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  decodeRecordList,
  readString,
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
    branchRef: readString(rec, "branch_ref", "refs/heads/main"),
    dirty: readString(rec, "dirty", "clean"),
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
}: {
  transport: TransportAdapter;
  diff?: DiffDocument;
  reportAst?: MarkdownDocumentAst;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [searchQuery, setSearchQuery] = useState("");
  const [intentSummary, setIntentSummary] = useState("Vérifier provenance ADR-09");
  const [fallbackDiff] = useState(() => providedDiff ?? buildTenThousandLineDiff(40));
  const [fallbackAst] = useState(() => providedAst ?? buildInitialReportAst());
  const effectiveDiff = providedDiff ?? fallbackDiff;
  const effectiveAst = providedAst ?? fallbackAst;

  const searchReq = useMemo<GuiQueryInput>(
    () => ({ project_id: DEFAULT_PROJECT_UUID, payload: { query: searchQuery } }),
    [searchQuery],
  );
  const emptyReq = useMemo<GuiQueryInput>(
    () => ({ project_id: DEFAULT_PROJECT_UUID, payload: {} }),
    [],
  );

  const knowledgeRead = useIpcRead(
    transport,
    "SearchKnowledge",
    searchReq,
    decodeKnowledge,
    attempt,
  );
  const worktreesRead = useIpcRead(transport, "ListWorktrees", emptyReq, decodeWorktrees, attempt);
  const resourcesRead = useIpcRead(
    transport,
    "BrowseResources",
    emptyReq,
    decodeResources,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  return (
    <div className="space-stack" aria-labelledby={headingId}>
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
                      <div>
                        <strong>{entry.title}</strong>
                        <span className="badge mono" style={{ marginLeft: "6px" }}>
                          {entry.kind}
                        </span>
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

            <h4 style={{ marginTop: "12px" }}>Ressources connectées</h4>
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
          </section>

          <section className="space-subcard" aria-label="Dépôts Git et worktrees liés">
            <h3>Dépôts Git &amp; Worktrees observés</h3>
            <QueryStateView
              reading={worktreesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun dépôt ou worktree Git enregistré."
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
          </section>
        </div>

        <div className="space-inline-form" style={{ marginTop: "12px" }}>
          <label className="space-field">
            <span>Intention de travail / requête découverte</span>
            <input
              className="control-input"
              value={intentSummary}
              onChange={(e) => {
                setIntentSummary(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            className="control-button control-button-primary"
            onPress={() => {
              void cmd.submit("DiscoverResources", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: { query: searchQuery || intentSummary },
              });
            }}
          >
            Lancer découverte (DiscoverResources)
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("DeclareWorkIntent", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: { summary: intentSummary },
              });
            }}
          >
            Déclarer intention (DeclareWorkIntent)
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("RecordDiscoveryDecision", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { decision: "reuse", strategy: "use_existing" },
              });
            }}
          >
            Décision reuse/create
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
          projectId={DEFAULT_PROJECT_UUID}
        />
      </section>

      <DiffAndReportPanel diff={effectiveDiff} reportAst={effectiveAst} />
    </div>
  );
}
