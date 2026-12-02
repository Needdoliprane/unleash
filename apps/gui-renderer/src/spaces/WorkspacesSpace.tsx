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
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  isValidUuid,
  readNumber,
  readOptionalString,
  readString,
  useProjectDirectory,
  useSpaceCommand,
} from "./shared";

type WorkspaceRow = { readonly id: string; readonly repoId: string; readonly status: string };

type GitObjectId = { readonly format: "sha1" | "sha256"; readonly hex: string };

type WorktreeRow = {
  readonly path: string;
  readonly worktreeId: string | null;
  readonly headOid: GitObjectId | null;
  readonly branchRef: string;
  readonly dirty: string;
  readonly ownership: string;
};

type WorktreesSnapshot = {
  readonly objectFormat: "sha1" | "sha256";
  readonly coverageStatus: string;
  readonly items: WorktreeRow[];
};

type MissionOption = {
  readonly id: string;
  readonly title: string;
  readonly revision: number;
};

function decodeWorkspaces(value: unknown): WorkspaceRow[] {
  return decodeRecordList(value, ["workspaces", "items"]).map((rec, idx) => ({
    id: readString(rec, "workspace_id", `ws-${String(idx)}`),
    repoId: readString(rec, "repo_id", "repo"),
    status: readString(rec, "status", "ready"),
  }));
}

function decodeWorktreesSnapshot(value: unknown): WorktreesSnapshot {
  const obj = asRecord(value);
  const fmtRaw = readString(obj, "object_format", "sha1");
  const objectFormat: "sha1" | "sha256" = fmtRaw === "sha256" ? "sha256" : "sha1";
  const coverageObj = asOptionalRecord(obj.coverage);
  const coverageStatus = coverageObj ? readString(coverageObj, "status", "incomplete") : "unknown";
  const rawItems = Array.isArray(obj.items) ? obj.items : [];
  const items = rawItems.map((entry, idx) => {
    const rec = asRecord(entry);
    const oidRec = asOptionalRecord(rec.head_oid);
    const oidHex = oidRec ? readOptionalString(oidRec, "hex") : null;
    const oidFmtRaw = oidRec ? readString(oidRec, "format", objectFormat) : objectFormat;
    const headOid: GitObjectId | null = oidHex
      ? { format: oidFmtRaw === "sha256" ? "sha256" : "sha1", hex: oidHex }
      : null;
    return {
      path: readString(rec, "path", `worktree-${String(idx)}`),
      worktreeId: readOptionalString(rec, "worktree_id"),
      headOid,
      branchRef: readString(rec, "branch_ref", "HEAD détachée"),
      dirty: readString(rec, "dirty", "unknown"),
      ownership: readString(rec, "ownership", "unknown"),
    };
  });
  return { objectFormat, coverageStatus, items };
}

function decodeMissionOptions(value: unknown): MissionOption[] {
  return decodeRecordList(value, ["missions", "items"]).flatMap((rec) => {
    const id = readOptionalString(rec, "mission_id");
    if (!id) {
      return [];
    }
    return [{ id, title: readString(rec, "title", id), revision: readNumber(rec, "revision", 1) }];
  });
}

export function WorkspacesSpace({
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
  const [selectedWorktreePath, setSelectedWorktreePath] = useState<string | null>(null);
  const [targetBranch, setTargetBranch] = useState("refs/heads/unleash/managed-dev");
  const [expectedTargetOidHex, setExpectedTargetOidHex] = useState("");
  const [workflowRunId, setWorkflowRunId] = useState("");
  const [strategy, setStrategy] = useState<"ff_only" | "merge_commit_or_ff" | "rebase_then_ff">(
    "ff_only",
  );
  const [preparedIntegrationId, setPreparedIntegrationId] = useState<string | null>(null);
  const demoDiff = useMemo(() => (demoMode ? buildTenThousandLineDiff(40) : null), [demoMode]);
  const demoAst = useMemo(() => (demoMode ? buildInitialReportAst() : null), [demoMode]);

  const projectsDir = useProjectDirectory(transport, null, attempt, daemonReady);
  const activeProject = projectsDir.selectedProjectId;
  const activeRepoId = projectsDir.selectedProject?.repositories[0]?.repoId ?? null;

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

  const workspacesRead = useIpcRead(
    transport,
    "ListWorkspaces",
    scopedReq,
    decodeWorkspaces,
    attempt,
  );
  const worktreesRead = useIpcRead(
    transport,
    "ListWorktrees",
    worktreesReq,
    decodeWorktreesSnapshot,
    attempt,
  );
  const missionsRead = useIpcRead(
    transport,
    "ListMissions",
    scopedReq,
    decodeMissionOptions,
    attempt,
  );

  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, (op, receipt) => {
    if (op === "PrepareIntegration" && receipt.aggregate_id) {
      setPreparedIntegrationId(receipt.aggregate_id);
    }
    refresh();
  });

  const worktrees = useMemo(
    () => (worktreesRead.state === "ready" ? worktreesRead.data.items : []),
    [worktreesRead],
  );
  const selectedWorktree = useMemo(() => {
    if (selectedWorktreePath) {
      const match = worktrees.find((w) => w.path === selectedWorktreePath);
      if (match) {
        return match;
      }
    }
    return worktrees[0] ?? null;
  }, [selectedWorktreePath, worktrees]);
  const diffReq = useMemo<GuiQueryInput | null>(() => {
    if (
      !daemonReady ||
      demoMode ||
      providedDiff !== undefined ||
      !activeProject ||
      (!activeRepoId && !selectedWorktree?.worktreeId)
    ) {
      return null;
    }
    const payload: Record<string, unknown> = {};
    if (activeRepoId) {
      payload.repo_id = activeRepoId;
    }
    if (selectedWorktree?.worktreeId) {
      payload.worktree_id = selectedWorktree.worktreeId;
    }
    return { project_id: activeProject, payload };
  }, [
    activeProject,
    activeRepoId,
    daemonReady,
    demoMode,
    providedDiff,
    selectedWorktree?.worktreeId,
  ]);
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
  const activeMission =
    missionsRead.state === "ready" && missionsRead.data[0] ? missionsRead.data[0] : null;
  const objectFormat = worktreesRead.state === "ready" ? worktreesRead.data.objectFormat : "sha1";

  const canPrepareIntegration = Boolean(
    activeProject &&
    activeRepoId &&
    activeMission &&
    selectedWorktree?.headOid &&
    expectedTargetOidHex.trim().length > 0 &&
    isValidUuid(workflowRunId) &&
    targetBranch.startsWith("refs/heads/"),
  );

  return (
    <section className="space-stack" aria-labelledby={headingId}>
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
            {!activeProject ? (
              <p className="space-empty-note">Aucun projet actif dans le catalogue.</p>
            ) : (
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
            )}
          </section>

          <section className="space-subcard" aria-label="Worktrees Git observés">
            <h3>Branches &amp; Worktrees gérés</h3>
            {!activeProject || !activeRepoId ? (
              <p className="space-empty-note">Aucun dépôt Git rattaché au projet sélectionné.</p>
            ) : (
              <QueryStateView
                reading={worktreesRead}
                emptyCheck={(snap) => snap.items.length === 0}
                emptyLabel="Aucun worktree Git actif."
                onRetry={refresh}
              >
                {(snap) => (
                  <>
                    <p className="space-muted mono">
                      Couverture : {snap.coverageStatus} · format {snap.objectFormat}
                    </p>
                    <ul className="space-list">
                      {snap.items.map((wt) => (
                        <li
                          key={wt.path}
                          className="space-list-row"
                          data-selected={selectedWorktree?.path === wt.path}
                        >
                          <div>
                            <strong className="mono">{wt.path}</strong>
                            <div className="mono space-muted">
                              {wt.branchRef} · {wt.ownership}
                            </div>
                          </div>
                          <div className="header-meta">
                            <span
                              className={`badge ${
                                wt.dirty === "dirty" ? "badge-attention" : "badge-success"
                              }`}
                            >
                              {wt.dirty}
                            </span>
                            <Button
                              className="control-button"
                              aria-pressed={selectedWorktree?.path === wt.path}
                              onPress={() => {
                                setSelectedWorktreePath(wt.path);
                              }}
                            >
                              Sélectionner
                            </Button>
                          </div>
                        </li>
                      ))}
                    </ul>
                  </>
                )}
              </QueryStateView>
            )}
          </section>
        </div>

        <div className="space-form-grid">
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
          <label className="space-field">
            <span>OID cible attendu (hex)</span>
            <input
              className="control-input mono"
              value={expectedTargetOidHex}
              placeholder="40 ou 64 caractères hexadécimaux…"
              onChange={(e) => {
                setExpectedTargetOidHex(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>ID Run workflow (UUID)</span>
            <input
              className="control-input mono"
              value={workflowRunId}
              placeholder="UUID du run opérationnel…"
              onChange={(e) => {
                setWorkflowRunId(e.currentTarget.value);
              }}
            />
          </label>
          <label className="space-field">
            <span>Stratégie d&apos;intégration</span>
            <select
              className="control-input mono"
              value={strategy}
              onChange={(e) => {
                const v = e.currentTarget.value;
                if (v === "ff_only" || v === "merge_commit_or_ff" || v === "rebase_then_ff") {
                  setStrategy(v);
                }
              }}
            >
              <option value="ff_only">ff_only</option>
              <option value="merge_commit_or_ff">merge_commit_or_ff</option>
              <option value="rebase_then_ff">rebase_then_ff</option>
            </select>
          </label>
        </div>

        <div className="space-actions space-mt-2">
          <Button
            className="control-button control-button-primary"
            isDisabled={!canPrepareIntegration}
            onPress={() => {
              if (!activeProject || !activeRepoId || !activeMission || !selectedWorktree?.headOid) {
                return;
              }
              void cmd.submit("PrepareIntegration", {
                projectId: activeProject,
                aggregateId: newUuid(),
                expectedRevision: 0,
                payload: {
                  repo_id: activeRepoId,
                  mission_id: activeMission.id,
                  source_oid: selectedWorktree.headOid,
                  target_ref: targetBranch.trim(),
                  expected_target_oid: {
                    format: objectFormat,
                    hex: expectedTargetOidHex.trim(),
                  },
                  strategy,
                  workflow_run_id: workflowRunId.trim(),
                  policy_version: "v1",
                  required_validation_ids: [],
                },
              });
            }}
          >
            Préparer intégration
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !preparedIntegrationId}
            onPress={() => {
              if (!activeProject || !preparedIntegrationId) {
                return;
              }
              void cmd.submit("PublishIntegration", {
                projectId: activeProject,
                aggregateId: preparedIntegrationId,
                expectedRevision: 1,
                payload: { target_ref: targetBranch.trim() },
              });
            }}
          >
            Publier intégration
          </Button>
          <Button
            className="control-button"
            isDisabled={!activeProject || !selectedWorktree?.worktreeId}
            onPress={() => {
              if (!activeProject || !selectedWorktree?.worktreeId) {
                return;
              }
              void cmd.submit("RetireWorktree", {
                projectId: activeProject,
                aggregateId: selectedWorktree.worktreeId,
                expectedRevision: 1,
                payload: {
                  worktree_id: selectedWorktree.worktreeId,
                  reason: "Nettoyage post-intégration",
                },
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
          projectId={activeProject}
          defaultAggregateId={preparedIntegrationId ?? selectedWorktree?.worktreeId ?? null}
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
            : "Aucun diff d'espace de travail disponible (sélectionnez un dépôt ou worktree actif)."
        }
        reportEmptyLabel="Aucun rapport sélectionné dans cet espace."
      />
    </section>
  );
}
