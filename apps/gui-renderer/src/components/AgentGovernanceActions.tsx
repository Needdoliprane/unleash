// SPDX-License-Identifier: Apache-2.0

import { useState } from "react";
import { Button } from "react-aria-components";
import type { AgentGovernance } from "./hierarchyData";
import type { useSpaceCommand } from "../spaces/shared";
import { isOrchestrationCommandLocked } from "../spaces/useOrchestrationCommand";

export function AgentGovernanceActions({
  agentId,
  governance,
  globalGovernance,
  command,
  fresh,
}: {
  agentId: string;
  governance: AgentGovernance | null;
  globalGovernance: AgentGovernance | null;
  command: ReturnType<typeof useSpaceCommand>;
  fresh: boolean;
}) {
  const [reason, setReason] = useState("");
  if (!governance) return null;
  const globalBlock = globalGovernance && globalGovernance.status !== "active";
  const locked = !fresh || !reason.trim() || isOrchestrationCommandLocked(command.state);
  function act(operation: "SuspendSubject" | "ResumeSubject" | "RevokeSubject") {
    if (!governance || locked) return;
    void command.submit(operation, {
      projectId: governance.scopeKind === "project" ? governance.scopeId : null,
      aggregateId: agentId,
      expectedRevision: governance.revision,
      payload: {
        subject_kind: "agent",
        subject_id: agentId,
        scope_kind: governance.scopeKind,
        scope_id: governance.scopeId,
        reason: reason.trim(),
      },
    });
  }
  return (
    <section className="hierarchy-governance" aria-label="Accès de cet agent">
      <h5>Accès de cet agent</h5>
      <p>
        {governance.status === "suspended"
          ? "Suspendu"
          : governance.status === "revoked"
            ? "Révoqué"
            : "Actif"}{" "}
        · {governance.scopeKind === "global" ? "Tous les projets" : "Ce projet"}
      </p>
      {governance.reason ? <p className="space-muted">{governance.reason}</p> : null}
      {globalBlock ? (
        <p className="space-muted">
          Une restriction globale s’applique également à cet agent ·{" "}
          {globalGovernance.status === "revoked" ? "révocation" : "suspension"}
          {globalGovernance.reason ? ` · ${globalGovernance.reason}` : ""}.
        </p>
      ) : null}
      {governance.status !== "revoked" ? (
        <>
          <label className="space-field">
            <span>Motif de la modification d’accès</span>
            <input
              className="control-input"
              value={reason}
              onChange={(event) => {
                setReason(event.currentTarget.value);
              }}
            />
          </label>
          <div className="space-actions">
            {governance.status === "suspended" ? (
              <Button
                className="control-button"
                isDisabled={locked}
                onPress={() => {
                  act("ResumeSubject");
                }}
              >
                Reprendre cet agent
              </Button>
            ) : (
              <Button
                className="control-button"
                isDisabled={locked}
                onPress={() => {
                  act("SuspendSubject");
                }}
              >
                Suspendre cet agent
              </Button>
            )}
          </div>
          <details className="space-muted">
            <summary>Révoquer l’accès de cet agent</summary>
            <p>
              La révocation retire l’autorisation d’agir{" "}
              {governance.scopeKind === "global" ? "dans tous les projets" : "dans ce projet"}. Elle
              est définitive.
            </p>
            <Button
              className="control-button"
              isDisabled={locked}
              onPress={() => {
                act("RevokeSubject");
              }}
            >
              Confirmer la révocation de cet agent
            </Button>
          </details>
        </>
      ) : null}
      {governance.guardPropagationState ? (
        <p className="space-muted">
          Propagation AI-Guard ·{" "}
          {governance.guardPropagationState === "local_only"
            ? "locale uniquement"
            : governance.guardPropagationState}
        </p>
      ) : null}
    </section>
  );
}
