// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { DiffAndReportPanel } from "../components/DiffAndReportPanel";
import { buildInitialReportAst, buildTenThousandLineDiff } from "../data/m0Fixtures";
import type { DiffDocument, GuiQueryInput, MarkdownDocumentAst, TransportAdapter } from "../ipc/types";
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

type WorkspaceRow = { readonly id: string; readonly repoId: string; readonly status: string };
type WorktreeRow = {
  readonly path: string;
  readonly branchRef: string;
  readonly dirty: string;
};

function decodeWorkspaces(value: unknown): WorkspaceRow[] {
  return decodeRecordList(value, ["workspaces", "items"]).map((rec, idx) => ({
    id: readString(rec, "workspace_id", `ws-${String(idx)}`),
    repoId: readString(rec, "repo_id", "repo"),
    status: readString(rec, "status", "ready"),
  }));
}

function decodeWorktrees(value: unknown): WorktreeRow[] {
  return decodeRecordList(value, ["items", "worktrees"]).map((rec, idx) => ({
    path: readString(rec, "path", `worktree-${String(idx)}`),
    branchRef: readString(rec, "branch_ref", "refs/heads/main"),
    dirty: readString(rec, "dirty", "unknown"),
  }));
}

export function WorkspacesSpace({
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
  const [targetBranch, setTargetBranch] = useState("refs/heads/unleash/managed-dev");
  const [fallbackDiff] = useState(() => providedDiff ?? buildTenThousandLineDiff(40));
  const [fallbackAst] = useState(() => providedAst ?? buildInitialReportAst());
  const effectiveDiff = providedDiff ?? fallbackDiff;
  const effectiveAst = providedAst ?? fallbackAst;

  const req = useMemo<GuiQueryInput>(
    () => ({ project_id: DEFAULT_PROJECT_UUID, payload: {} }),
    [],
  );
  const workspacesRead = useIpcRead(transport, "ListWorkspaces", req, decodeWorkspaces, attempt);
  const worktreesRead = useIpcRead(transport, "ListWorktrees", req, decodeWorktrees, attempt);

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
              Espaces de travail, Worktrees Git &amp; Intégrations
            </h2>
            <p className="space-subtitle">
              Lots, dépendances, retrait contrôlé de worktrees et remédiation{" "}
              <code>blocked_target_checkout</code> sans jamais déplacer un checkout humain.
            </p>
          </div>
          <Button className="control-button" onPress={refresh}>
            Réobserver worktrees
          </Button>
        </div>

        <div className="space-grid">
          <section className="space-subcard" aria-label="Lots et dépôts">
            <h3>Lots &amp; Espaces de travail</h3>
            <QueryStateView
              reading={workspacesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun dépôt requis pour un projet généraliste sans Git."
              onRetry={refresh}
            >
              {(workspaces) => (
                <ul className="space-list">
                  {workspaces.map((ws) => (
                    <li key={ws.id} className="space-list-row">
                      <strong className="mono">
                        {ws.id} ({ws.repoId})
                      </strong>
                      <span className="badge badge-success">{ws.status}</span>
                    </li>
                  ))}
                </ul>
              )}
            </QueryStateView>
          </section>

          <section className="space-subcard" aria-label="Worktrees Git observés">
            <h3>Branches &amp; Worktrees gérés</h3>
            <QueryStateView
              reading={worktreesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun worktree Git actif."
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
                      <span
                        className={`badge ${
                          wt.dirty === "dirty" ? "badge-attention" : "badge-success"
                        }`}
                      >
                        {wt.dirty}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </QueryStateView>
          </section>
        </div>

        <div className="space-inline-form" style={{ marginTop: "12px" }}>
          <label className="space-field">
            <span>Branche cible gérée (remède blocked_target_checkout)</span>
            <input
              className="control-input mono"
              value={targetBranch}
              onChange={(e) => {
                setTargetBranch(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            className="control-button control-button-primary"
            onPress={() => {
              void cmd.submit("PrepareIntegration", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: { target_branch: targetBranch },
              });
            }}
          >
            Préparer intégration
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("PublishIntegration", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { target_branch: targetBranch },
              });
            }}
          >
            Publier intégration
          </Button>
          <Button
            className="control-button"
            onPress={() => {
              void cmd.submit("RetireWorktree", {
                projectId: DEFAULT_PROJECT_UUID,
                aggregateId: DEFAULT_AGGREGATE_UUID,
                expectedRevision: 1,
                payload: { reason: "Nettoyage post-intégration" },
              });
            }}
          >
            Retirer worktree (RetireWorktree)
          </Button>
        </div>

        <CommandFeedbackBox
          state={cmd.state}
          testId="workspaces-command-feedback"
          onRetryPreserved={() => {
            void cmd.retryPreserved();
          }}
          onInspectReceipt={() => {
            void cmd.inspectReceipt();
          }}
        />

        <ParityOperationDrawer
          spaceId="workspaces"
          transport={transport}
          projectId={DEFAULT_PROJECT_UUID}
        />
      </section>

      <DiffAndReportPanel diff={effectiveDiff} reportAst={effectiveAst} />
    </div>
  );
}
