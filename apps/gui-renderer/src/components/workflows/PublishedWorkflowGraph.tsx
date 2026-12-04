// SPDX-License-Identifier: Apache-2.0

import { useMemo } from "react";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { asRecord, readOptionalNumber, readOptionalString, readString } from "../../spaces/shared";
import { WorkflowGraph } from "./WorkflowGraph";
import { buildWorkflowGraph, parseWorkflowSource } from "./workflowGraphModel";

export function PublishedWorkflowGraph({
  transport,
  projectId,
  versionId,
  digest,
  title = "Étapes de la version",
}: {
  transport: TransportAdapter;
  projectId: string;
  versionId: string;
  digest?: string;
  title?: string;
}) {
  const versionRequest = useMemo<GuiQueryInput>(
    () => ({
      project_id: projectId,
      payload: { workflow_version_id: versionId },
    }),
    [projectId, versionId],
  );
  const versionRead = useIpcRead(transport, "GetWorkflowVersion", versionRequest, asRecord);
  const version = versionRead.state === "ready" ? versionRead.data : null;
  const versionDigest =
    version && version.workflow_version_id === versionId
      ? readOptionalString(version, "content_hash")
      : null;
  const reportId =
    version && versionDigest && (!digest || versionDigest === digest)
      ? readOptionalString(version, "validation_report_id")
      : null;
  const reportRequest = useMemo<GuiQueryInput | null>(
    () =>
      reportId
        ? {
            project_id: projectId,
            payload: { validation_report_id: reportId },
          }
        : null,
    [projectId, reportId],
  );
  const reportRead = useIpcRead(transport, "GetWorkflowValidation", reportRequest, asRecord);
  const report = reportRead.state === "ready" ? reportRead.data : null;
  const reportMatches =
    report !== null &&
    reportId !== null &&
    report.project_id === projectId &&
    report.validation_report_id === reportId &&
    report.normalized_digest === versionDigest &&
    report.status === "valid";
  const draftId = reportMatches ? readOptionalString(report, "draft_id") : null;
  const revision = reportMatches ? readOptionalNumber(report, "draft_revision") : null;
  const textHash = reportMatches ? readOptionalString(report, "draft_digest") : null;
  const draftRequest = useMemo<GuiQueryInput | null>(
    () =>
      draftId && revision && textHash
        ? {
            project_id: projectId,
            payload: { draft_id: draftId },
          }
        : null,
    [draftId, projectId, revision, textHash],
  );
  const draftRead = useIpcRead(transport, "GetWorkflowDraft", draftRequest, asRecord);
  const draft = draftRead.state === "ready" ? draftRead.data : null;
  const draftMatches =
    draft &&
    draftId !== null &&
    draft.project_id === projectId &&
    draft.draft_id === draftId &&
    draft.revision === revision &&
    draft.text_hash === textHash;
  const graph =
    draftMatches && version
      ? buildWorkflowGraph(
          parseWorkflowSource(readString(draft, "text")),
          readString(version, "visibility", "published"),
        )
      : null;

  if (graph) {
    return (
      <WorkflowGraph
        key={versionId}
        title={title}
        description="Le graphe représente la source conservée à la révision validée."
        graph={graph}
      />
    );
  }
  if (
    versionRead.state === "loading" ||
    (reportId !== null && reportRead.state === "loading") ||
    (draftRequest !== null && draftRead.state === "loading")
  ) {
    return (
      <p className="space-muted" role="status">
        Lecture de la définition…
      </p>
    );
  }
  return (
    <p className="space-empty-note" role="status">
      La source de la révision validée est indisponible pour cette version.
    </p>
  );
}
