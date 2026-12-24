// SPDX-License-Identifier: Apache-2.0

import { Button } from "react-aria-components";
import { useRuntimeContext } from "../ipc/runtimeContext";
import type { TransportAdapter } from "../ipc/types";
import { CommandFeedbackBox, useSpaceCommand } from "./shared";

export function KnowledgeIndexAction({
  transport,
  projectId,
  unavailable,
  disabled,
  onChange,
}: {
  transport: TransportAdapter;
  projectId: string;
  unavailable: boolean;
  disabled: boolean;
  onChange: () => void;
}) {
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const command = useSpaceCommand(transport, onChange);
  const busy = command.state.kind === "submitting";
  const blocked =
    command.state.kind === "outcome_unknown" ||
    command.state.kind === "retryable" ||
    command.state.kind === "stale_lineage";
  return (
    <div className="knowledge-index-action">
      <Button
        className="control-button control-button-primary"
        isDisabled={readOnlySession || disabled || busy || blocked}
        onPress={() => {
          if (readOnlySession) return;
          void command.submit("RebuildIndex", {
            projectId,
            payload: {
              scope: "project",
              reason: "Reconstruction demandée depuis les connaissances",
            },
          });
        }}
      >
        {busy
          ? "Reconstruction en cours…"
          : unavailable
            ? "Construire l’index"
            : "Reconstruire l’index"}
      </Button>
      <CommandFeedbackBox
        state={command.state}
        testId="knowledge-index-feedback"
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
      />
    </div>
  );
}
