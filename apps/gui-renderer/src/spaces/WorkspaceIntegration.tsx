// SPDX-License-Identifier: Apache-2.0

import { useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { SmartField } from "../components/SmartField";
import { workflowStateLabel } from "../components/workflows/workflowGraphModel";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { CatalogDetails, CatalogSteps, branchLabel } from "./catalogPresentation";
import {
  CommandFeedbackBox,
  asOptionalRecord,
  decodeRecordList,
  isValidUuid,
  readOptionalString,
  readString,
  useSpaceCommand,
} from "./shared";

export type GitObjectId = { readonly format: "sha1" | "sha256"; readonly hex: string };
export type WorktreeRow = {
  readonly path: string;
  readonly worktreeId: string | null;
  readonly headOid: GitObjectId | null;
  readonly branchRef: string | null;
  readonly dirty: string;
  readonly ownership: string;
};

const strategies = [
  {
    value: "ff_only",
    label: "Avance simple",
    description: "Avance de la branche sans nouveau commit de fusion",
  },
  { value: "merge_commit_or_ff", label: "Fusion", description: "Fusion avec commit si nécessaire" },
  { value: "rebase_then_ff", label: "Rebasage puis avance simple" },
];

function decodeRuns(value: unknown) {
  return decodeRecordList(value, ["items", "runs"]).flatMap((record) => {
    const id = readOptionalString(record, "run_id");
    const missionId = readOptionalString(record, "mission_id");
    if (!id || !missionId) return [];
    return [
      {
        id,
        missionId,
        workflow: readString(record, "workflow_version_id", "Workflow"),
        state: readString(record, "state", "unknown"),
        purpose: readOptionalString(record, "purpose"),
      },
    ];
  });
}

function decodeMissions(value: unknown) {
  return decodeRecordList(value, ["items", "missions"]).flatMap((record) => {
    const id = readOptionalString(record, "mission_id");
    if (!id) return [];
    const title = readOptionalString(record, "title");
    return [
      {
        id,
        title: title && title !== id ? title : "Mission sans titre",
        state: readOptionalString(record, "state"),
      },
    ];
  });
}

function decodePolicyVersion(value: unknown): string | null {
  const summary = asOptionalRecord(value);
  const policy =
    asOptionalRecord(summary?.project_policy) ?? asOptionalRecord(summary?.global_policy);
  return policy ? readOptionalString(policy, "policy_version") : null;
}

export function WorkspaceIntegration({
  transport,
  activeProject,
  activeRepoId,
  source,
  worktrees,
  attempt,
  defaultBranch,
  onChange,
  onPrepared,
}: {
  transport: TransportAdapter;
  activeProject: string;
  activeRepoId: string;
  source: WorktreeRow;
  worktrees: readonly WorktreeRow[];
  attempt: number;
  defaultBranch: string | null;
  onChange: () => void;
  onPrepared: (id: string) => void;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const request = useMemo<GuiQueryInput>(
    () => ({ project_id: activeProject, payload: {} }),
    [activeProject],
  );
  const runsRead = useIpcRead(transport, "ListRuns", request, decodeRuns, attempt);
  const missionsRead = useIpcRead(transport, "ListMissions", request, decodeMissions, attempt);
  const policyRead = useIpcRead(
    transport,
    "ReadPolicySummary",
    request,
    decodePolicyVersion,
    attempt,
  );
  const missions =
    missionsRead.state === "ready" ? missionsRead.data : (missionsRead.previousData ?? []);
  const runs = (runsRead.state === "ready" ? runsRead.data : (runsRead.previousData ?? [])).filter(
    (run) => {
      const mission = missions.find((item) => item.id === run.missionId);
      return (
        run.state === "running" &&
        (run.purpose === null || run.purpose === "operational") &&
        (mission?.state == null || mission.state === "active")
      );
    },
  );
  const observedPolicy = policyRead.state === "ready" ? policyRead.data : policyRead.previousData;

  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [advancedRunId, setAdvancedRunId] = useState("");
  const [advancedMissionId, setAdvancedMissionId] = useState<string | null>(null);
  const [manualPolicy, setManualPolicy] = useState("");
  const [targetEntry, setTargetEntry] = useState<string | null>(null);
  const [manualTarget, setManualTarget] = useState<{ ref: string; hex: string } | null>(null);
  const [strategy, setStrategy] = useState("ff_only");
  const [prepared, setPrepared] = useState<{
    id: string;
    revision: number;
    target: string;
    selection: string;
  } | null>(null);
  const submitted = useRef<{ target: string; selection: string } | null>(null);
  const command = useSpaceCommand(transport, (operation, receipt) => {
    if (operation === "PrepareIntegration" && submitted.current) {
      const candidatePrefix = "integration-candidate:";
      const candidateId =
        receipt.result_ref && receipt.result_ref.startsWith(candidatePrefix)
          ? receipt.result_ref.slice(candidatePrefix.length)
          : receipt.aggregate_id;
      setPrepared({
        id: candidateId,
        revision: receipt.new_revision,
        ...submitted.current,
      });
      onPrepared(candidateId);
    }
    if (operation === "PublishIntegration") setPrepared(null);
    onChange();
  });

  const observedDefault = defaultBranch ? branchLabel(defaultBranch) : null;
  const sourceName = source.branchRef ? branchLabel(source.branchRef) : "Commit détaché";
  const baseTarget = observedDefault && observedDefault !== sourceName ? observedDefault : "";
  const target = targetEntry ?? baseTarget;
  const targetName = branchLabel(target.trim());
  const targetRef = targetName ? `refs/heads/${targetName}` : "";
  const branchNames = [
    ...new Set(
      [
        ...(baseTarget ? [baseTarget] : []),
        ...worktrees.flatMap((item) => (item.branchRef ? [branchLabel(item.branchRef)] : [])),
      ].filter((name) => name !== sourceName),
    ),
  ];
  const targetWorktree = worktrees.find((item) => item.branchRef === targetRef);
  const targetOid = targetWorktree?.headOid;
  const hex = manualTarget?.ref === targetRef ? manualTarget.hex : (targetOid?.hex ?? "");

  const selectedRun =
    runs.find((run) => run.id === selectedRunId) ??
    (!advancedRunId && selectedRunId === null && runs.length === 1 ? runs[0] : undefined);
  const runId = selectedRun?.id ?? advancedRunId.trim();
  const missionId = selectedRun?.missionId ?? advancedMissionId ?? missions[0]?.id ?? null;
  const policyVersion = observedPolicy ?? manualPolicy.trim();
  const busy = command.state.kind === "submitting";
  const canPrepare = Boolean(
    !readOnlySession &&
    targetRef &&
    source.headOid &&
    hex.trim() &&
    missionId &&
    isValidUuid(runId) &&
    policyVersion &&
    !busy,
  );
  const selection = JSON.stringify([
    source.headOid?.hex,
    targetRef,
    hex.trim(),
    missionId,
    runId,
    strategy,
    policyVersion,
  ]);
  const matchPrepared = prepared?.selection === selection;

  return (
    <CatalogDetails title="Préparer une intégration">
      <CatalogSteps
        labels={[sourceName, targetName || "Branche cible", "Publication"]}
        label="Source, destination et publication"
        activeStep={matchPrepared ? 2 : 1}
      />
      <div className="catalog-fields">
        <SmartField
          label="Exécution du workflow"
          options={runs.map((run, index) => ({
            value: run.id,
            label:
              missions.find((mission) => mission.id === run.missionId)?.title ??
              `Exécution ${String(index + 1)}`,
            description: workflowStateLabel(run.state),
            keywords: [run.id, run.workflow, run.state],
          }))}
          value={selectedRun?.id ?? ""}
          onValueChange={(id) => {
            setSelectedRunId(id);
            if (id) setAdvancedRunId("");
          }}
          clearable
          loading={runsRead.state === "loading"}
          emptyMessage="Aucune exécution opérationnelle en cours observée pour ce projet."
        />
        <SmartField
          label="Branche cible"
          placeholder="Choisir ou saisir une branche"
          options={branchNames.map((name) => ({ value: name, label: name }))}
          value={target}
          onValueChange={setTargetEntry}
          allowCustomValue
        />
        <SmartField
          label="Stratégie d’intégration"
          options={strategies}
          value={strategy}
          onValueChange={setStrategy}
        />
      </div>
      {targetRef && !targetOid ? (
        <p className="catalog-caption">
          Le commit de cette branche n’a pas été observé. Vous pouvez renseigner la valeur attendue
          dans les détails techniques.
        </p>
      ) : null}
      {targetWorktree && targetWorktree.path !== source.path ? (
        <p className="catalog-caption">
          La branche cible est ouverte dans une autre copie de travail.
        </p>
      ) : null}
      {!observedPolicy && policyRead.state !== "loading" ? (
        <p className="catalog-caption">
          Version de politique indisponible. Vous pouvez renseigner la version attendue dans les
          détails techniques.
        </p>
      ) : null}
      <CatalogDetails title="Détails techniques de l’intégration">
        <div className="catalog-fields">
          <label className="space-field">
            <span>OID cible attendu</span>
            <input
              className="control-input mono"
              value={hex}
              onChange={(event) => {
                setManualTarget({ ref: targetRef, hex: event.currentTarget.value });
              }}
            />
          </label>
          {!selectedRun ? (
            <label className="space-field">
              <span>ID Run workflow</span>
              <input
                className="control-input mono"
                value={advancedRunId}
                onChange={(event) => {
                  setAdvancedRunId(event.currentTarget.value);
                }}
              />
            </label>
          ) : null}
          {!selectedRun && missions.length > 1 ? (
            <SmartField
              label="Mission de l’exécution"
              options={missions.map((mission) => ({ value: mission.id, label: mission.title }))}
              value={missionId ?? ""}
              onValueChange={(value) => {
                setAdvancedMissionId(value || null);
              }}
            />
          ) : null}
          {!observedPolicy ? (
            <label className="space-field">
              <span>Version de politique attendue</span>
              <input
                className="control-input"
                value={manualPolicy}
                onChange={(event) => {
                  setManualPolicy(event.currentTarget.value);
                }}
              />
            </label>
          ) : null}
        </div>
      </CatalogDetails>
      <div className="space-actions">
        <Button
          className="control-button control-button-primary"
          isDisabled={!canPrepare}
          onPress={() => {
            if (!source.headOid || !missionId || !canPrepare) return;
            submitted.current = { target: targetRef, selection };
            void command.submit("PrepareIntegration", {
              projectId: activeProject,
              payload: {
                repo_id: activeRepoId,
                mission_id: missionId,
                source_oid: source.headOid,
                target_ref: targetRef,
                expected_target_oid: {
                  format: targetOid?.format ?? source.headOid.format,
                  hex: hex.trim(),
                },
                strategy,
                workflow_run_id: runId,
                policy_version: policyVersion,
                required_validation_ids: [],
              },
            });
          }}
        >
          Préparer l’intégration
        </Button>
        {prepared && matchPrepared ? (
          <Button
            className="control-button"
            isDisabled={readOnlySession || busy}
            onPress={() => {
              if (readOnlySession) return;
              void command.submit("PublishIntegration", {
                projectId: activeProject,
                aggregateId: prepared.id,
                expectedRevision: prepared.revision,
                payload: { target_ref: prepared.target },
              });
            }}
          >
            Publier l’intégration
          </Button>
        ) : null}
      </div>
      <CommandFeedbackBox
        state={command.state}
        testId="workspaces-command-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
    </CatalogDetails>
  );
}
