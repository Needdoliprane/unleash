// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import { TimelinePanel } from "../components/TimelinePanel";
import { WorkflowRunPanel } from "../components/WorkflowRunPanel";
import type { GuiQueryInput, TimelineEventItem, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import { AutomationsSpace } from "./AutomationsSpace";
import {
  CommandFeedbackBox,
  DEFAULT_AGGREGATE_UUID,
  DEFAULT_PROJECT_UUID,
  ParityOperationDrawer,
  QueryStateView,
  SpaceSubNav,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "./shared";

type WorkflowCatalogRow = {
  readonly id: string;
  readonly version: number;
  readonly status: string;
  readonly digest: string;
};

function decodeWorkflows(value: unknown): WorkflowCatalogRow[] {
  return decodeRecordList(value, ["workflows", "items"]).map((rec, idx) => ({
    id: readString(rec, "workflow_id", readString(rec, "id", `wf-${String(idx)}`)),
    version: readNumber(rec, "version", 1),
    status: readString(rec, "status", "published"),
    digest: readString(rec, "digest", "sha256:0000"),
  }));
}

function WorkflowDraftsSection({ transport }: { transport: TransportAdapter }) {
  const [attempt, setAttempt] = useState(0);
  const [draftSource, setDraftSource] = useState("workflow sample {\n  step validate {}\n}");
  const [draftId] = useState(() => newUuid());
  const req = useMemo<GuiQueryInput>(() => ({ project_id: DEFAULT_PROJECT_UUID, payload: {} }), []);
  const workflowsRead = useIpcRead(transport, "ListWorkflows", req, decodeWorkflows, attempt);
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);
  const cmd = useSpaceCommand(transport, refresh);

  return (
    <section className="panel-card space-panel" aria-label="Brouillons, validation et publication">
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Brouillons, normalisation, validation &amp; publication</h3>
          <p className="space-subtitle">
            Les brouillons restent non exécutables jusqu&apos;à validation et publication
            versionnée.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser workflows
        </Button>
      </div>

      <QueryStateView
        reading={workflowsRead}
        emptyCheck={(items) => items.length === 0}
        emptyLabel="Aucun workflow publié dans ce projet."
        onRetry={refresh}
      >
        {(workflows) => (
          <ul className="space-list">
            {workflows.map((wf) => (
              <li key={`${wf.id}-${String(wf.version)}`} className="space-list-row">
                <div>
                  <strong className="mono">
                    {wf.id}@{String(wf.version)}
                  </strong>
                  <div className="mono space-muted">{wf.digest}</div>
                </div>
                <span className="badge badge-success">{wf.status}</span>
              </li>
            ))}
          </ul>
        )}
      </QueryStateView>

      <label className="space-field" style={{ marginTop: "12px" }}>
        <span>Source DSL WORKFLOW (édition sous révision attendue)</span>
        <textarea
          className="control-input mono"
          rows={4}
          value={draftSource}
          onChange={(e) => {
            setDraftSource(e.currentTarget.value);
          }}
        />
      </label>

      <div className="space-actions" style={{ marginTop: "8px" }}>
        <Button
          className="control-button control-button-primary"
          onPress={() => {
            void cmd.submit("CreateWorkflowDraft", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: draftId,
              expectedRevision: 0,
              payload: { source_text: draftSource },
            });
          }}
        >
          Créer un brouillon workflow
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("SaveWorkflowDraft", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: { source_text: draftSource },
            });
          }}
        >
          Sauvegarder brouillon
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("NormalizeWorkflowDraft", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: {},
            });
          }}
        >
          Normaliser AST
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("ValidateWorkflowDraft", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: {},
            });
          }}
        >
          Valider brouillon
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("SimulateWorkflow", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: { seed: 42 },
            });
          }}
        >
          Simuler (fixtures)
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("PublishWorkflowVersion", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: draftId,
              expectedRevision: 1,
              payload: { previous_version: 0 },
            });
          }}
        >
          Publier version
        </Button>
        <Button
          className="control-button"
          onPress={() => {
            void cmd.submit("PauseRun", {
              projectId: DEFAULT_PROJECT_UUID,
              aggregateId: DEFAULT_AGGREGATE_UUID,
              expectedRevision: 1,
              payload: { reason: "Pause demandée depuis Workflows" },
            });
          }}
        >
          Pause Run
        </Button>
      </div>

      <CommandFeedbackBox
        state={cmd.state}
        testId="workflows-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      <ParityOperationDrawer
        spaceId="workflows"
        transport={transport}
        projectId={DEFAULT_PROJECT_UUID}
      />
    </section>
  );
}

export function WorkflowsSpace({
  transport,
  totalEvents = 1000,
  laggingCount = 0,
  selectedEventId = null,
  onSelectEvent,
}: {
  transport: TransportAdapter;
  totalEvents?: number;
  laggingCount?: number;
  selectedEventId?: string | null;
  onSelectEvent?: (item: TimelineEventItem) => void;
}) {
  const headingId = useId();
  const [subView, setSubView] = useState<"runs" | "drafts" | "automations" | "timeline">("runs");

  return (
    <div className="space-stack" aria-labelledby={headingId}>
      <div className="panel-card space-subnav-bar">
        <h2 id={headingId} className="sr-only">
          Espace Workflows et Procédures
        </h2>
        <SpaceSubNav
          label="Sous-vues de Workflows"
          activeId={subView}
          onChange={(id) => {
            if (id === "runs" || id === "drafts" || id === "automations" || id === "timeline") {
              setSubView(id);
            }
          }}
          items={[
            { id: "runs", label: "Exécutions (Runs)" },
            { id: "drafts", label: "Brouillons & Validation" },
            { id: "automations", label: "Procédures F019 & Q-20" },
            { id: "timeline", label: "Timeline workflow" },
          ]}
        />
      </div>

      {subView === "runs" ? <WorkflowRunPanel transport={transport} /> : null}
      {subView === "drafts" ? <WorkflowDraftsSection transport={transport} /> : null}
      {subView === "automations" ? <AutomationsSpace transport={transport} /> : null}
      {subView === "timeline" ? (
        <TimelinePanel
          totalEvents={totalEvents}
          laggingCount={laggingCount}
          selectedEventId={selectedEventId}
          onSelectEvent={(item) => {
            onSelectEvent?.(item);
          }}
        />
      ) : null}
    </div>
  );
}
